//! 端口扫描模块：多线程批量扫描目标主机的端口状态，支持被动 Banner 抓取与 JSON 导出。
//!
//! TCP/UDP 的状态判定逻辑复用 `port_check` 模块，与单端口检测（`opsctl net port check`）
//! 保持完全一致的协议判定规则。

use crate::error::NetError;
use crate::port_check::{PortState, classify_tcp_connect, probe_udp};
use serde::Serialize;
use std::io::Read;
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

/// 内置常用端口表（端口、服务名），按常见程度大致排序，供 `--top N` 使用。
pub const TOP_PORTS: &[(u16, &str)] = &[
    (80, "http"),
    (443, "https"),
    (22, "ssh"),
    (21, "ftp"),
    (23, "telnet"),
    (25, "smtp"),
    (53, "dns"),
    (110, "pop3"),
    (143, "imap"),
    (3306, "mysql"),
    (3389, "rdp"),
    (5432, "postgresql"),
    (6379, "redis"),
    (8080, "http-alt"),
    (8443, "https-alt"),
    (27017, "mongodb"),
    (9200, "elasticsearch"),
    (1521, "oracle"),
    (445, "smb"),
    (139, "netbios-ssn"),
    (135, "msrpc"),
    (111, "rpcbind"),
    (995, "pop3s"),
    (993, "imaps"),
    (465, "smtps"),
    (587, "smtp-submission"),
    (161, "snmp"),
    (123, "ntp"),
    (389, "ldap"),
    (636, "ldaps"),
    (2049, "nfs"),
    (1433, "mssql"),
    (5900, "vnc"),
    (5984, "couchdb"),
    (11211, "memcached"),
    (2181, "zookeeper"),
    (9092, "kafka"),
    (5000, "http-alt2"),
    (8081, "http-alt3"),
    (9000, "http-alt4"),
    (6000, "x11"),
    (631, "ipp"),
    (873, "rsync"),
    (1194, "openvpn"),
    (1723, "pptp"),
    (500, "isakmp"),
    (514, "syslog"),
    (69, "tftp"),
    (67, "dhcp-server"),
    (68, "dhcp-client"),
    (179, "bgp"),
    (520, "rip"),
    (3690, "svn"),
    (9418, "git"),
    (5222, "xmpp"),
    (5060, "sip"),
    (1900, "ssdp"),
    (3000, "http-dev"),
    (4000, "http-dev2"),
    (8000, "http-dev3"),
    (8888, "http-dev4"),
    (9090, "http-dev5"),
    (6667, "irc"),
    (119, "nntp"),
    (543, "klogin"),
    (544, "kshell"),
    (512, "exec"),
    (513, "login"),
    (1025, "nfs-alt"),
    (1026, "nfs-alt2"),
    (1027, "nfs-alt3"),
    (1080, "socks"),
    (3128, "squid-proxy"),
    (8008, "http-alt6"),
    (8090, "http-alt7"),
    (8800, "http-alt8"),
    (10000, "webmin"),
    (20000, "usermin"),
    (27015, "steam"),
    (25565, "minecraft"),
    (5353, "mdns"),
    (49152, "upnp-alt"),
    (62078, "ios-sync"),
    (32400, "plex"),
    (8086, "influxdb"),
    (9042, "cassandra"),
    (7000, "cassandra-alt"),
    (50070, "hadoop-namenode"),
    (60010, "hbase"),
    (2375, "docker"),
    (2376, "docker-tls"),
    (6443, "kubernetes-api"),
    (10250, "kubelet"),
    (4443, "https-alt2"),
    (8880, "http-alt9"),
    (990, "ftps"),
    (992, "telnets"),
    (20, "ftp-data"),
    (79, "finger"),
];

/// 查表获取端口对应的常见服务名（仅为提示，不代表实际运行的服务）。
pub fn service_name(port: u16) -> Option<&'static str> {
    TOP_PORTS.iter().find(|(p, _)| *p == port).map(|(_, s)| *s)
}

/// 扫描使用的传输协议。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanProtocol {
    Tcp,
    Udp,
}

/// 扫描目标规格：单端口 / 端口范围 / 内置常用端口表前 N 个。
#[derive(Debug, Clone)]
pub enum PortSpec {
    Single(u16),
    Range(u16, u16),
    Top(usize),
}

impl PortSpec {
    pub fn resolve(&self) -> Result<Vec<u16>, NetError> {
        match self {
            PortSpec::Single(p) => Ok(vec![*p]),
            PortSpec::Range(start, end) => {
                if start > end {
                    return Err(NetError::Validation(format!("端口范围无效: {start}-{end}")));
                }
                Ok((*start..=*end).collect())
            }
            PortSpec::Top(n) => Ok(TOP_PORTS.iter().take(*n).map(|(p, _)| *p).collect()),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ScanResult {
    pub port: u16,
    pub protocol: &'static str,
    pub state: PortState,
    pub service: Option<&'static str>,
    pub banner: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScanSummary {
    pub target: String,
    pub protocol: &'static str,
    pub total: usize,
    pub open_count: usize,
    pub results: Vec<ScanResult>,
}

/// 多线程端口扫描。`on_progress(done, total)` 在每个端口扫描完成后被调用，
/// 用于实时展示进度；结果按端口号排序后返回。单端口检测（`port check`）
/// 和批量扫描共享同一套协议判定逻辑（见 `port_check::classify_tcp_connect`
/// / `port_check::probe_udp`），结果语义完全一致。
pub fn scan<F>(
    target: IpAddr,
    protocol: ScanProtocol,
    ports: Vec<u16>,
    threads: usize,
    timeout: Duration,
    mut on_progress: F,
) -> ScanSummary
where
    F: FnMut(usize, usize),
{
    let total = ports.len();
    let worker_count = threads.max(1).min(total.max(1));

    let (task_tx, task_rx) = mpsc::channel::<u16>();
    let task_rx = Arc::new(Mutex::new(task_rx));
    let (result_tx, result_rx) = mpsc::channel::<ScanResult>();

    for port in ports {
        // receiver 一定存活到这里，发送不会失败。
        let _ = task_tx.send(port);
    }
    drop(task_tx);

    let mut handles = Vec::with_capacity(worker_count);
    for _ in 0..worker_count {
        let task_rx = Arc::clone(&task_rx);
        let result_tx = result_tx.clone();
        handles.push(thread::spawn(move || {
            loop {
                let next = {
                    let rx = task_rx.lock().unwrap();
                    rx.recv()
                };
                let port = match next {
                    Ok(p) => p,
                    Err(_) => break,
                };
                let addr = SocketAddr::new(target, port);
                let result = scan_one(addr, protocol, timeout);
                if result_tx.send(result).is_err() {
                    break;
                }
            }
        }));
    }
    drop(result_tx);

    let mut results = Vec::with_capacity(total);
    let mut done = 0usize;
    for result in result_rx {
        done += 1;
        on_progress(done, total);
        results.push(result);
    }

    for handle in handles {
        let _ = handle.join();
    }

    results.sort_by_key(|r| r.port);
    let open_count = results
        .iter()
        .filter(|r| r.state == PortState::Open)
        .count();

    ScanSummary {
        target: target.to_string(),
        protocol: match protocol {
            ScanProtocol::Tcp => "tcp",
            ScanProtocol::Udp => "udp",
        },
        total,
        open_count,
        results,
    }
}

fn scan_one(addr: SocketAddr, protocol: ScanProtocol, timeout: Duration) -> ScanResult {
    match protocol {
        ScanProtocol::Tcp => {
            let outcome = classify_tcp_connect(TcpStream::connect_timeout(&addr, timeout));
            let (state, stream) = match outcome {
                Ok((state, stream)) => (state, stream),
                // IO 错误（非 refused/timeout）在批量扫描中按未知端口处理，
                // 不中断整批任务；错误详情通过 tracing 记录即可，这里只需结果。
                Err(_) => (PortState::OpenOrFiltered, None),
            };
            let banner = stream.and_then(|mut s| grab_tcp_banner(&mut s));
            ScanResult {
                port: addr.port(),
                protocol: "tcp",
                state,
                service: service_name(addr.port()),
                banner,
            }
        }
        ScanProtocol::Udp => {
            let (state, data) = match probe_udp(addr, timeout) {
                Ok(outcome) => outcome,
                Err(_) => (PortState::OpenOrFiltered, None),
            };
            let banner = data.map(|d| format_banner_bytes(&d));
            ScanResult {
                port: addr.port(),
                protocol: "udp",
                state,
                service: service_name(addr.port()),
                banner,
            }
        }
    }
}

/// 被动 Banner 抓取：连接成功后等待对端主动发送的数据（2 秒超时），
/// 不发送任何探测包。适用于 SSH/FTP/SMTP 等握手即发 banner 的协议；
/// 对于需要客户端先发请求的协议（如 HTTP）通常拿不到数据，这是预期行为。
fn grab_tcp_banner(stream: &mut TcpStream) -> Option<String> {
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    let mut buf = [0u8; 256];
    match stream.read(&mut buf) {
        Ok(n) if n > 0 => Some(format_banner_bytes(&buf[..n])),
        _ => None,
    }
}

/// 把探测响应格式化为可读文本：优先按 UTF-8 展示，不可打印字节落回十六进制。
fn format_banner_bytes(data: &[u8]) -> String {
    let text = String::from_utf8_lossy(data).trim().to_string();
    if !text.is_empty() && text.chars().all(|c| !c.is_control() || c == '\n') {
        text
    } else {
        crate::hexdump::format_hex_dump(data).trim().to_string()
    }
}

/// 将扫描结果导出为 JSON 文件。
pub fn export_json(summary: &ScanSummary, path: &std::path::Path) -> Result<(), NetError> {
    let content = serde_json::to_string_pretty(summary)
        .map_err(|e| NetError::Other(format!("JSON 序列化失败: {e}")))?;
    std::fs::write(path, content)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn resolves_single_port() {
        let ports = PortSpec::Single(80).resolve().unwrap();
        assert_eq!(ports, vec![80]);
    }

    #[test]
    fn resolves_port_range() {
        let ports = PortSpec::Range(100, 103).resolve().unwrap();
        assert_eq!(ports, vec![100, 101, 102, 103]);
    }

    #[test]
    fn rejects_inverted_range() {
        assert!(PortSpec::Range(200, 100).resolve().is_err());
    }

    #[test]
    fn resolves_top_n_common_ports() {
        let ports = PortSpec::Top(5).resolve().unwrap();
        assert_eq!(ports.len(), 5);
        assert_eq!(ports[0], 80);
    }

    #[test]
    fn scan_detects_open_and_closed_tcp_ports() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let open_port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            while let Ok((stream, _)) = listener.accept() {
                drop(stream);
            }
        });

        let closed_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let closed_port = closed_listener.local_addr().unwrap().port();
        drop(closed_listener);

        let target: IpAddr = "127.0.0.1".parse().unwrap();
        let mut progress_calls = 0;
        let summary = scan(
            target,
            ScanProtocol::Tcp,
            vec![open_port, closed_port],
            4,
            Duration::from_millis(500),
            |_, _| progress_calls += 1,
        );

        assert_eq!(summary.total, 2);
        assert_eq!(summary.protocol, "tcp");
        assert_eq!(progress_calls, 2);
        let open = summary
            .results
            .iter()
            .find(|r| r.port == open_port)
            .unwrap();
        assert_eq!(open.state, PortState::Open);
        let closed = summary
            .results
            .iter()
            .find(|r| r.port == closed_port)
            .unwrap();
        assert_eq!(closed.state, PortState::Closed);
    }

    #[test]
    fn exports_json_to_file() {
        let summary = ScanSummary {
            target: "127.0.0.1".into(),
            protocol: "tcp",
            total: 1,
            open_count: 1,
            results: vec![ScanResult {
                port: 80,
                protocol: "tcp",
                state: PortState::Open,
                service: Some("http"),
                banner: None,
            }],
        };
        let tmp =
            std::env::temp_dir().join(format!("opsctl-net-scan-test-{}.json", std::process::id()));
        export_json(&summary, &tmp).unwrap();
        let content = std::fs::read_to_string(&tmp).unwrap();
        assert!(content.contains("\"open_count\": 1"));
        assert!(content.contains("\"state\": \"open\""));
        std::fs::remove_file(&tmp).ok();
    }

    #[test]
    fn format_banner_bytes_falls_back_to_hex_for_binary_data() {
        let printable = format_banner_bytes(b"SSH-2.0-OpenSSH_9.6\r\n");
        assert_eq!(printable, "SSH-2.0-OpenSSH_9.6");

        let binary = format_banner_bytes(&[0x00, 0x01, 0xff, 0xfe]);
        assert!(binary.contains("00 01 ff fe"));
    }
}
