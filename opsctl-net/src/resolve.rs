use crate::error::NetError;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};

/// 解析主机名或 IP 到 IPv4 地址列表（当前阶段仅处理 IPv4，IPv6 预留）。
///
/// 输入可以是 IP 字面量或域名；内部统一走 `ToSocketAddrs`（系统 resolver），
/// 失败时返回 `NetError::Resolve`。
pub fn resolve_ipv4(host: &str, port: u16) -> Result<SocketAddr, NetError> {
    let mut addrs = (host, port)
        .to_socket_addrs()
        .map_err(|e| NetError::Resolve(format!("解析 {host} 失败: {e}")))?;

    addrs
        .find(|a| a.is_ipv4())
        .ok_or_else(|| NetError::Resolve(format!("{host} 没有可用的 IPv4 地址")))
}

/// 仅解析主机名/IP 到 IPv4 地址（不绑定端口，用于 traceroute 等无端口场景）。
pub fn resolve_ipv4_addr(host: &str) -> Result<IpAddr, NetError> {
    // 端口号对纯地址解析无意义，用 0 占位触发系统 resolver。
    let sock = resolve_ipv4(host, 0)?;
    Ok(sock.ip())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_ip_literal() {
        let addr = resolve_ipv4("127.0.0.1", 80).unwrap();
        assert_eq!(addr.ip().to_string(), "127.0.0.1");
        assert_eq!(addr.port(), 80);
    }

    #[test]
    fn rejects_unresolvable_host() {
        let err = resolve_ipv4("this-host-should-not-exist.invalid", 80);
        assert!(err.is_err());
    }
}
