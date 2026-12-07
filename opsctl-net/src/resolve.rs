//! 主机名解析：仅请求 IPv4（A 记录），不查询 AAAA。
//!
//! 标准库的 `ToSocketAddrs` 在大多数平台上以 `AF_UNSPEC` 调用系统
//! `getaddrinfo`，即使我们只需要 IPv4 地址也会连带查询 AAAA 记录。当权威
//! DNS 对两种记录分别响应、且单次查询本身就有明显延迟时，这会让解析耗时
//! 几乎翻倍（实测：AF_UNSPEC 约 2s，仅 AF_INET 约 1s，等于一次 DNS 查询
//! 的真实网络延迟）。这里直接用 `AF_INET` hint 调用 `getaddrinfo`，跳过
//! 无用的 AAAA 查询，把解析耗时降到一次查询的量级。
//!
//! IP 字面量直接解析，不经过 DNS，零延迟。

use crate::error::NetError;
use std::ffi::CString;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::ptr;
use std::sync::mpsc;
use std::time::Duration;

/// 解析主机名或 IP 字面量到 IPv4 地址（当前阶段仅处理 IPv4，IPv6 预留）。
pub fn resolve_ipv4_addr(host: &str) -> Result<IpAddr, NetError> {
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        return Ok(IpAddr::V4(ip));
    }

    let c_host =
        CString::new(host).map_err(|_| NetError::Resolve(format!("主机名包含非法字符: {host}")))?;

    let mut hints: libc::addrinfo = unsafe { std::mem::zeroed() };
    hints.ai_family = libc::AF_INET;
    hints.ai_socktype = libc::SOCK_STREAM;

    let mut res: *mut libc::addrinfo = ptr::null_mut();
    // SAFETY: c_host 是有效的 NUL 结尾字符串；res 用于接收输出，初始为 null。
    let rc = unsafe { libc::getaddrinfo(c_host.as_ptr(), ptr::null(), &hints, &mut res) };
    if rc != 0 {
        return Err(NetError::Resolve(format!(
            "{host} 没有可用的 IPv4 地址 (getaddrinfo: {})",
            gai_strerror(rc)
        )));
    }

    // SAFETY: rc == 0 时 getaddrinfo 保证 res 非空且指向至少一个节点；
    // 用 guard 确保函数提前返回/panic 时也会释放，避免内存泄漏。
    struct Guard(*mut libc::addrinfo);
    impl Drop for Guard {
        fn drop(&mut self) {
            unsafe { libc::freeaddrinfo(self.0) };
        }
    }
    let _guard = Guard(res);

    // SAFETY: res 非空（已检查），ai_family 已限定为 AF_INET，
    // 所以 ai_addr 一定指向一个有效的 sockaddr_in。
    let sockaddr = unsafe { &*((*res).ai_addr as *const libc::sockaddr_in) };
    let ip = Ipv4Addr::from(sockaddr.sin_addr.s_addr.to_ne_bytes());
    Ok(IpAddr::V4(ip))
}

/// 解析主机名/IP 并附加端口号，用于需要 `SocketAddr` 的场景（建立连接等）。
pub fn resolve_ipv4(host: &str, port: u16) -> Result<SocketAddr, NetError> {
    match resolve_ipv4_addr(host)? {
        IpAddr::V4(v4) => Ok(SocketAddr::V4(SocketAddrV4::new(v4, port))),
        IpAddr::V6(_) => unreachable!("resolve_ipv4_addr 只会返回 IPv4 地址"),
    }
}

/// 反向 DNS 解析：IPv4 地址 -> 主机名。供 traceroute 等需要展示每一跳域名
/// 的场景使用；查不到（NXDOMAIN、无 PTR 记录等）时返回 `None`，不是错误。
///
/// 在独立线程中调用阻塞的 `getnameinfo`，用 `timeout` 做硬上限：部分中间
/// 路由器的反向解析可能很慢甚至永远不回，不能让它拖慢整个 traceroute。
/// 超时后的后台线程会在系统调用返回时自然退出，不会残留。
pub fn reverse_dns_ipv4(ip: Ipv4Addr, timeout: Duration) -> Option<String> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(reverse_dns_ipv4_blocking(ip));
    });
    rx.recv_timeout(timeout).ok().flatten()
}

fn reverse_dns_ipv4_blocking(ip: Ipv4Addr) -> Option<String> {
    let mut sockaddr: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    sockaddr.sin_family = libc::AF_INET as libc::sa_family_t;
    sockaddr.sin_addr.s_addr = u32::from_ne_bytes(ip.octets());

    let mut host_buf = [0u8; 256];
    // SAFETY: sockaddr 是有效的 sockaddr_in，长度与之匹配；host_buf 足够大
    // 容纳 getnameinfo 写入的 NUL 结尾主机名（不请求服务名，故传 null/0）。
    let rc = unsafe {
        libc::getnameinfo(
            &sockaddr as *const _ as *const libc::sockaddr,
            std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
            host_buf.as_mut_ptr() as *mut libc::c_char,
            host_buf.len() as libc::socklen_t,
            ptr::null_mut(),
            0,
            0,
        )
    };
    if rc != 0 {
        return None;
    }
    // SAFETY: rc == 0 时 getnameinfo 保证写入了 NUL 结尾字符串。
    let hostname = unsafe { std::ffi::CStr::from_ptr(host_buf.as_ptr() as *const libc::c_char) }
        .to_string_lossy()
        .into_owned();
    // getnameinfo 查不到 PTR 记录时会原样返回 IP 的文本形式，这种情况
    // 等价于"没有主机名"，统一归一化为 None 让调用方只展示 IP。
    if hostname == ip.to_string() {
        None
    } else {
        Some(hostname)
    }
}

fn gai_strerror(code: i32) -> String {
    // SAFETY: gai_strerror 返回的是静态字符串指针，不需要释放。
    unsafe {
        let ptr = libc::gai_strerror(code);
        if ptr.is_null() {
            format!("错误码 {code}")
        } else {
            std::ffi::CStr::from_ptr(ptr).to_string_lossy().into_owned()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_ip_literal_without_dns() {
        let addr = resolve_ipv4("127.0.0.1", 80).unwrap();
        assert_eq!(addr.ip().to_string(), "127.0.0.1");
        assert_eq!(addr.port(), 80);
    }

    #[test]
    fn resolves_ip_literal_addr_only() {
        let ip = resolve_ipv4_addr("127.0.0.1").unwrap();
        assert_eq!(ip, IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)));
    }

    #[test]
    fn rejects_unresolvable_host() {
        let err = resolve_ipv4("this-host-should-not-exist.invalid", 80);
        assert!(err.is_err());
    }

    #[test]
    fn reverse_dns_of_loopback_does_not_hang() {
        // 127.0.0.1 在大多数系统上能反解成 localhost，但即使查不到也必须在
        // 超时内返回，不能阻塞测试本身。
        let result = reverse_dns_ipv4(Ipv4Addr::new(127, 0, 0, 1), Duration::from_millis(800));
        // 不对结果内容做强断言（依赖 /etc/hosts 配置），只验证调用能正常返回。
        let _ = result;
    }

    #[test]
    fn reverse_dns_times_out_quickly_for_unresolvable_ip() {
        // TEST-NET-1 (RFC 5737) 文档保留地址，预期没有 PTR 记录；
        // 关键验证点是函数遵守超时，不会无限期阻塞。
        let start = std::time::Instant::now();
        let result = reverse_dns_ipv4(Ipv4Addr::new(192, 0, 2, 1), Duration::from_millis(500));
        assert!(start.elapsed() < Duration::from_secs(2));
        let _ = result;
    }
}
