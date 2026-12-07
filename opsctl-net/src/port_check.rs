//! 端口测试模块：检测单个 TCP/UDP 端口的开放状态。

use crate::error::NetError;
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

#[derive(Debug, Clone)]
pub struct PortCheckResult {
    pub target: SocketAddr,
    pub protocol: &'static str,
    pub state: PortState,
    pub elapsed: Duration,
}

/// TCP 端口检测：尝试完成三次握手，成功即为 open，超时/拒绝为对应状态。
pub fn check_tcp(target: SocketAddr, timeout: Duration) -> Result<PortCheckResult, NetError> {
    let start = Instant::now();
    let result = TcpStream::connect_timeout(&target, timeout);
    let elapsed = start.elapsed();

    let state = match result {
        Ok(_) => PortState::Open,
        Err(e) if e.kind() == ErrorKind::ConnectionRefused => PortState::Closed,
        Err(e) if e.kind() == ErrorKind::TimedOut => PortState::OpenOrFiltered,
        Err(e) => return Err(NetError::Io(e)),
    };

    Ok(PortCheckResult {
        target,
        protocol: "tcp",
        state,
        elapsed,
    })
}

/// UDP 端口检测：发送空探测包，利用已连接 UDP socket 在收到
/// ICMP port unreachable 后下一次 I/O 会返回 `ConnectionRefused` 的特性判断关闭；
/// 收到任何响应数据视为 open；超时内无任何信号则只能判定 open|filtered
/// （UDP 协议本身无法严格区分"端口开放但静默"与"被防火墙丢弃"）。
pub fn check_udp(target: SocketAddr, timeout: Duration) -> Result<PortCheckResult, NetError> {
    let start = Instant::now();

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
    let send_result = socket.send(&[]);

    let state = match send_result {
        Err(e) if e.kind() == ErrorKind::ConnectionRefused => PortState::Closed,
        Err(e) => return Err(NetError::Io(e)),
        Ok(_) => {
            let mut buf = [0u8; 512];
            match socket.recv(&mut buf) {
                Ok(_) => PortState::Open,
                Err(e) if e.kind() == ErrorKind::ConnectionRefused => PortState::Closed,
                Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {
                    PortState::OpenOrFiltered
                }
                Err(e) => return Err(NetError::Io(e)),
            }
        }
    };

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
}
