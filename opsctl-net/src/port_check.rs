//! 端口测试模块：检测单个 TCP/UDP 端口的开放状态。
//!
//! 核心判定逻辑（`classify_tcp_connect` / `probe_udp`）被 `port_scan` 模块
//! 复用，保证单端口检测与批量扫描在协议判定上完全一致。

use crate::error::NetError;
use serde::Serialize;
use std::io::ErrorKind;
use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortState {
    /// 端口开放（TCP 三次握手成功，或 UDP 收到响应数据）
    Open,
    /// 端口关闭（TCP 被 RST 拒绝，或 UDP 收到 ICMP port unreachable）
    Closed,
    /// 无法判定：UDP 协议本身无法区分"开放但静默"与"被过滤"
    OpenOrFiltered,
}

impl PortState {
    pub fn as_str(self) -> &'static str {
        match self {
            PortState::Open => "open",
            PortState::Closed => "closed",
            PortState::OpenOrFiltered => "open|filtered",
        }
    }
}

impl Serialize for PortState {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

#[derive(Debug, Clone)]
pub struct PortCheckResult {
    pub target: SocketAddr,
    pub protocol: &'static str,
    pub state: PortState,
    pub elapsed: Duration,
}

/// 根据 TCP 连接尝试的结果判定端口状态。成功时把已建立的连接一并返回，
/// 供调用方（如端口扫描的 Banner 抓取）继续复用，避免二次连接。
pub(crate) fn classify_tcp_connect(
    result: std::io::Result<TcpStream>,
) -> Result<(PortState, Option<TcpStream>), NetError> {
    match result {
        Ok(stream) => Ok((PortState::Open, Some(stream))),
        Err(e) if e.kind() == ErrorKind::ConnectionRefused => Ok((PortState::Closed, None)),
        Err(e) if e.kind() == ErrorKind::TimedOut => Ok((PortState::OpenOrFiltered, None)),
        Err(e) => Err(NetError::Io(e)),
    }
}

/// UDP 端口探测：发送空探测包，利用已连接 UDP socket 在收到
/// ICMP port unreachable 后下一次 I/O 会返回 `ConnectionRefused` 的特性判断关闭；
/// 收到任何响应数据视为 open（数据一并返回，供扫描场景当作 Banner 使用）；
/// 超时内无任何信号则只能判定 open|filtered（UDP 协议本身无法严格区分
/// "端口开放但静默"与"被防火墙丢弃"）。
pub(crate) fn probe_udp(
    target: SocketAddr,
    timeout: Duration,
) -> Result<(PortState, Option<Vec<u8>>), NetError> {
    let bind_addr: SocketAddr = if target.is_ipv4() {
        "0.0.0.0:0".parse().unwrap()
    } else {
        "[::]:0".parse().unwrap()
    };
    let socket = UdpSocket::bind(bind_addr)?;
    socket.connect(target)?;
    socket.set_read_timeout(Some(timeout))?;
    socket.set_write_timeout(Some(timeout))?;

    // 空探测包：目的只是触发对端协议栈的响应或 ICMP 不可达，不针对具体应用层协议。
    match socket.send(&[]) {
        Err(e) if e.kind() == ErrorKind::ConnectionRefused => Ok((PortState::Closed, None)),
        Err(e) => Err(NetError::Io(e)),
        Ok(_) => {
            let mut buf = [0u8; 512];
            match socket.recv(&mut buf) {
                Ok(n) => Ok((PortState::Open, Some(buf[..n].to_vec()))),
                Err(e) if e.kind() == ErrorKind::ConnectionRefused => Ok((PortState::Closed, None)),
                Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {
                    Ok((PortState::OpenOrFiltered, None))
                }
                Err(e) => Err(NetError::Io(e)),
            }
        }
    }
}

/// TCP 端口检测：尝试完成三次握手，成功即为 open，超时/拒绝为对应状态。
pub fn check_tcp(target: SocketAddr, timeout: Duration) -> Result<PortCheckResult, NetError> {
    let start = Instant::now();
    let (state, _stream) = classify_tcp_connect(TcpStream::connect_timeout(&target, timeout))?;
    Ok(PortCheckResult {
        target,
        protocol: "tcp",
        state,
        elapsed: start.elapsed(),
    })
}

/// UDP 端口检测：见 [`probe_udp`] 的判定逻辑说明。
pub fn check_udp(target: SocketAddr, timeout: Duration) -> Result<PortCheckResult, NetError> {
    let start = Instant::now();
    let (state, _data) = probe_udp(target, timeout)?;
    Ok(PortCheckResult {
        target,
        protocol: "udp",
        state,
        elapsed: start.elapsed(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn detects_open_tcp_port() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let _accept_thread = std::thread::spawn(move || {
            let _ = listener.accept();
        });
        let result = check_tcp(addr, Duration::from_millis(500)).unwrap();
        assert_eq!(result.state, PortState::Open);
    }

    #[test]
    fn detects_closed_tcp_port() {
        // 绑定一个端口后立即释放，大概率在本机处于无人监听状态，
        // 对本地回环地址未监听端口的连接会立即收到 RST。
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let result = check_tcp(addr, Duration::from_millis(500)).unwrap();
        assert_eq!(result.state, PortState::Closed);
    }

    #[test]
    fn port_state_serializes_to_expected_strings() {
        assert_eq!(serde_json::to_string(&PortState::Open).unwrap(), "\"open\"");
        assert_eq!(
            serde_json::to_string(&PortState::Closed).unwrap(),
            "\"closed\""
        );
        assert_eq!(
            serde_json::to_string(&PortState::OpenOrFiltered).unwrap(),
            "\"open|filtered\""
        );
    }
}
