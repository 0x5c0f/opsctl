use std::net::IpAddr;
use std::path::PathBuf;
use std::time::Duration;

use opsctl_net::{self, PortSpec, PortState, ScanProtocol};

use crate::cli::{NetSubcommands, PortSubcommands};

pub fn handle_net(sub: &NetSubcommands, json: bool) -> super::HandlerResult {
    let result = match sub {
        NetSubcommands::TcpPing {
            host,
            port,
            count,
            interval_ms,
            timeout_ms,
        } => handle_tcp_ping(host, *port, *count, *interval_ms, *timeout_ms, json),
        NetSubcommands::Traceroute {
            host,
            max_hops,
            probes,
            timeout_ms,
        } => handle_traceroute(host, *max_hops, *probes, *timeout_ms, json),
        NetSubcommands::Port { sub } => handle_port(sub, json),
    };
    result.map_err(|e| opsctl_core::OpsctlError::Other(format!("网络工具操作失败: {e}")))
}

fn handle_port(sub: &PortSubcommands, json: bool) -> Result<(), opsctl_net::NetError> {
    match sub {
        PortSubcommands::Check {
            host,
            port,
            udp,
            timeout_ms,
        } => handle_port_check(host, *port, *udp, *timeout_ms, json),
        PortSubcommands::Scan {
            host,
            port,
            range,
            top,
            udp,
            threads,
            timeout_ms,
            export,
        } => handle_port_scan(PortScanArgs {
            host,
            port: *port,
            range: range.as_deref(),
            top: *top,
            udp: *udp,
            threads: *threads,
            timeout_ms: *timeout_ms,
            export: export.as_deref(),
            json,
        }),
    }
}

fn handle_tcp_ping(
    host: &str,
    port: u16,
    count: u32,
    interval_ms: u64,
    timeout_ms: u64,
    json: bool,
) -> Result<(), opsctl_net::NetError> {
    let target = opsctl_net::resolve::resolve_ipv4(host, port)?;
    println!("TCP PING {host} ({target}):{port}");

    let mut attempts = Vec::new();
    let stats = opsctl_net::run_tcp_ping(
        target,
        count,
        Duration::from_millis(interval_ms),
        Duration::from_millis(timeout_ms),
        |attempt| {
            if json {
                attempts.push(attempt.clone());
            } else if attempt.success {
                println!(
                    "seq={} 已连接 {} 耗时={:.1}ms",
                    attempt.seq,
                    attempt.target,
                    attempt.elapsed.as_secs_f64() * 1000.0
                );
            } else {
                println!(
                    "seq={} 连接失败 {} ({})",
                    attempt.seq,
                    attempt.target,
                    attempt.error.as_deref().unwrap_or("unknown")
                );
            }
        },
    )?;

    if json {
        let attempts_json: Vec<serde_json::Value> = attempts
            .iter()
            .map(|a| {
                serde_json::json!({
                    "seq": a.seq,
                    "success": a.success,
                    "elapsed_ms": a.elapsed.as_secs_f64() * 1000.0,
                    "error": a.error,
                })
            })
            .collect();
        let summary = serde_json::json!({
            "target": target.to_string(),
            "attempted": stats.attempted,
            "succeeded": stats.succeeded,
            "success_rate": stats.success_rate(),
            "min_ms": stats.min().map(|d| d.as_secs_f64() * 1000.0),
            "max_ms": stats.max().map(|d| d.as_secs_f64() * 1000.0),
            "avg_ms": stats.avg().map(|d| d.as_secs_f64() * 1000.0),
            "attempts": attempts_json,
        });
        println!("{}", serde_json::to_string_pretty(&summary).unwrap());
    } else {
        println!();
        println!(
            "--- {target} tcp ping 统计 ---\n已发送 {} 次，成功 {} 次，成功率 {:.1}%",
            stats.attempted,
            stats.succeeded,
            stats.success_rate()
        );
        if let (Some(min), Some(avg), Some(max)) = (stats.min(), stats.avg(), stats.max()) {
            println!(
                "rtt min/avg/max = {:.1}/{:.1}/{:.1} ms",
                min.as_secs_f64() * 1000.0,
                avg.as_secs_f64() * 1000.0,
                max.as_secs_f64() * 1000.0
            );
        }
    }

    Ok(())
}

fn handle_port_check(
    host: &str,
    port: u16,
    udp: bool,
    timeout_ms: u64,
    json: bool,
) -> Result<(), opsctl_net::NetError> {
    let target = opsctl_net::resolve::resolve_ipv4(host, port)?;
    let timeout = Duration::from_millis(timeout_ms);
    let result = if udp {
        opsctl_net::check_udp(target, timeout)?
    } else {
        opsctl_net::check_tcp(target, timeout)?
    };

    if json {
        let out = serde_json::json!({
            "target": result.target.to_string(),
            "protocol": result.protocol,
            "state": result.state.as_str(),
            "elapsed_ms": result.elapsed.as_secs_f64() * 1000.0,
        });
        println!("{}", serde_json::to_string_pretty(&out).unwrap());
    } else {
        let icon = match result.state {
            PortState::Open => "✅",
            PortState::Closed => "❌",
            PortState::OpenOrFiltered => "⚠️",
        };
        println!(
            "{icon} {} [{}] {} ({:.1}ms)",
            result.target,
            result.protocol,
            result.state.as_str(),
            result.elapsed.as_secs_f64() * 1000.0
        );
    }

    Ok(())
}

struct PortScanArgs<'a> {
    host: &'a str,
    port: Option<u16>,
    range: Option<&'a str>,
    top: Option<usize>,
    udp: bool,
    threads: usize,
    timeout_ms: u64,
    export: Option<&'a str>,
    json: bool,
}

fn handle_port_scan(args: PortScanArgs) -> Result<(), opsctl_net::NetError> {
    let PortScanArgs {
        host,
        port,
        range,
        top,
        udp,
        threads,
        timeout_ms,
        export,
        json,
    } = args;

    let spec = parse_port_spec(port, range, top)?;
    let ports = spec.resolve()?;
    let target: IpAddr = opsctl_net::resolve::resolve_ipv4_addr(host)?;
    let protocol = if udp {
        ScanProtocol::Udp
    } else {
        ScanProtocol::Tcp
    };
    let proto_label = if udp { "udp" } else { "tcp" };

    if !json {
        println!(
            "扫描 {host} ({target}) [{proto_label}]，共 {} 个端口",
            ports.len()
        );
    }

    let total = ports.len();
    let summary = opsctl_net::scan(
        target,
        protocol,
        ports,
        threads,
        Duration::from_millis(timeout_ms),
        |done, _| {
            if !json {
                eprint!("\r进度: {done}/{total}");
                if done == total {
                    eprintln!();
                }
            }
        },
    );

    if let Some(path) = export {
        opsctl_net::export_scan_json(&summary, &PathBuf::from(path))?;
        if !json {
            println!("结果已导出: {path}");
        }
    }

    if json {
        println!("{}", serde_json::to_string_pretty(&summary).unwrap());
    } else {
        println!(
            "扫描完成: {} 个端口开放 / 共 {} 个",
            summary.open_count, summary.total
        );
        for r in summary
            .results
            .iter()
            .filter(|r| r.state == PortState::Open)
        {
            let service = r.service.unwrap_or("-");
            let banner = r.banner.as_deref().unwrap_or("");
            println!("  {}/{}  open  {service}  {banner}", r.port, r.protocol);
        }
    }

    Ok(())
}

fn parse_port_spec(
    port: Option<u16>,
    range: Option<&str>,
    top: Option<usize>,
) -> Result<PortSpec, opsctl_net::NetError> {
    let provided = [port.is_some(), range.is_some(), top.is_some()]
        .iter()
        .filter(|b| **b)
        .count();
    if provided != 1 {
        return Err(opsctl_net::NetError::Validation(
            "必须且只能指定 -p / --range / --top 三者之一".into(),
        ));
    }

    if let Some(p) = port {
        return Ok(PortSpec::Single(p));
    }
    if let Some(r) = range {
        let (start, end) = r.split_once('-').ok_or_else(|| {
            opsctl_net::NetError::Validation(format!("端口范围格式错误: {r}，应为 start-end"))
        })?;
        let start: u16 = start
            .trim()
            .parse()
            .map_err(|_| opsctl_net::NetError::Validation(format!("无效起始端口: {start}")))?;
        let end: u16 = end
            .trim()
            .parse()
            .map_err(|_| opsctl_net::NetError::Validation(format!("无效结束端口: {end}")))?;
        return Ok(PortSpec::Range(start, end));
    }
    if let Some(n) = top {
        return Ok(PortSpec::Top(n));
    }
    unreachable!("provided == 1 已保证三者之一存在")
}

fn handle_traceroute(
    host: &str,
    max_hops: u8,
    probes: u32,
    timeout_ms: u64,
    json: bool,
) -> Result<(), opsctl_net::NetError> {
    let addr = opsctl_net::resolve::resolve_ipv4_addr(host)?;
    let target_v4 = match addr {
        IpAddr::V4(v4) => v4,
        IpAddr::V6(_) => {
            return Err(opsctl_net::NetError::Validation(
                "traceroute 当前仅支持 IPv4，IPv6 将在后续版本支持".into(),
            ));
        }
    };

    if !json {
        println!("traceroute to {host} ({target_v4}), 最多 {max_hops} 跳, 每跳探测 {probes} 次\n");
        println!(
            "{:>3}  {:<40} {:>7} {:>5} {:>8} {:>8} {:>8}",
            "跳数", "主机", "丢包率", "发送", "最好(ms)", "平均(ms)", "最差(ms)"
        );
    }

    let mut hops_json = Vec::new();
    let hops = opsctl_net::run_traceroute(
        target_v4,
        max_hops,
        probes,
        Duration::from_millis(timeout_ms),
        |hop| {
            if json {
                hops_json.push(hop.clone());
            } else {
                let host_label = match (&hop.hostname, hop.addr) {
                    (Some(name), Some(addr)) => format!("{name} ({addr})"),
                    (None, Some(addr)) => addr.to_string(),
                    (_, None) => "???".to_string(),
                };
                let fmt_ms = |d: Option<Duration>| match d {
                    Some(d) => format!("{:.1}", d.as_secs_f64() * 1000.0),
                    None => "-".to_string(),
                };
                let suffix = if hop.reached_target {
                    "  ← 到达目标"
                } else {
                    ""
                };
                println!(
                    "{:>3}  {:<40} {:>6.0}% {:>5} {:>8} {:>8} {:>8}{}",
                    hop.ttl,
                    host_label,
                    hop.loss_pct(),
                    hop.sent,
                    fmt_ms(hop.best),
                    fmt_ms(hop.avg),
                    fmt_ms(hop.worst),
                    suffix
                );
            }
        },
    )?;

    if json {
        let out: Vec<serde_json::Value> = hops
            .iter()
            .map(|h| {
                serde_json::json!({
                    "ttl": h.ttl,
                    "addr": h.addr.map(|a| a.to_string()),
                    "hostname": h.hostname,
                    "sent": h.sent,
                    "received": h.received,
                    "loss_pct": h.loss_pct(),
                    "best_ms": h.best.map(|d| d.as_secs_f64() * 1000.0),
                    "avg_ms": h.avg.map(|d| d.as_secs_f64() * 1000.0),
                    "worst_ms": h.worst.map(|d| d.as_secs_f64() * 1000.0),
                    "reached_target": h.reached_target,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&out).unwrap());
    } else if !hops.iter().any(|h| h.reached_target) {
        println!("\n未在 {max_hops} 跳内到达目标，可尝试增大 -m 的值。");
    }

    Ok(())
}
