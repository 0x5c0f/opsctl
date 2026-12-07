//! 路由追踪模块（IPv4，raw ICMP socket，需要 root/CAP_NET_RAW）。
//!
//! 原理：发送逐跳递增 TTL 的 ICMP Echo Request，TTL 耗尽时中间路由器会回
//! ICMP Time Exceeded（type 11），到达目标后收到 Echo Reply（type 0）即止。
//! IPv6 暂不支持，预留给后续版本（ICMPv6 + IPV6_UNICAST_HOPS）。
//!
//! 参考 mtr 的体验：每一跳发送多次探测（而不是单次），统计丢包率和
//! 最好/平均/最差延迟，并对每跳地址做反向 DNS 解析，方便不熟悉网络细节
//! 的用户也能看懂结果（单次探测偶尔丢包/抖动很正常，多次探测的统计才
//! 能反映真实链路状况）。

use crate::error::NetError;
use crate::resolve::reverse_dns_ipv4;
use socket2::{Domain, Protocol, SockAddr, Socket, Type};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::time::{Duration, Instant};

/// 每跳默认探测次数，与 mtr/traceroute 的常见默认值一致。
pub const DEFAULT_PROBES_PER_HOP: u32 = 3;
/// 反向 DNS 解析的超时上限：不能让一跳的 PTR 查询拖慢整个追踪。
const REVERSE_DNS_TIMEOUT: Duration = Duration::from_millis(800);

/// 单跳的汇总结果：多次探测的统计，而不是单次探测的瞬时值。
#[derive(Debug, Clone)]
pub struct TraceHop {
    pub ttl: u8,
    /// 该跳响应的源地址；全部探测都超时时为 None（这一跳完全不可见）。
    pub addr: Option<IpAddr>,
    /// 反向解析出的主机名；没有 PTR 记录或解析超时时为 None。
    pub hostname: Option<String>,
    pub sent: u32,
    pub received: u32,
    /// 最好/平均/最差延迟，只统计收到响应的探测。
    pub best: Option<Duration>,
    pub avg: Option<Duration>,
    pub worst: Option<Duration>,
    /// 是否为目标主机本身（Echo Reply），用于调用方判断是否提前结束。
    pub reached_target: bool,
}

impl TraceHop {
    pub fn loss_pct(&self) -> f64 {
        if self.sent == 0 {
            return 0.0;
        }
        (1.0 - self.received as f64 / self.sent as f64) * 100.0
    }
}

enum ProbeOutcome {
    TimeExceeded,
    EchoReply,
}

/// 执行一次 IPv4 traceroute。每一跳发送 `probes_per_hop` 次探测后汇总成
/// 一个 `TraceHop`，再调用 `on_hop`（因此是逐跳实时输出，不是等全部跳数
/// 跑完才出结果）。达到 `max_hops` 或目标回复 Echo Reply 后停止。
pub fn run<F>(
    target: Ipv4Addr,
    max_hops: u8,
    probes_per_hop: u32,
    timeout: Duration,
    mut on_hop: F,
) -> Result<Vec<TraceHop>, NetError>
where
    F: FnMut(&TraceHop),
{
    let probes_per_hop = probes_per_hop.max(1);
    let socket = Socket::new(Domain::IPV4, Type::RAW, Some(Protocol::ICMPV4)).map_err(|e| {
        if e.raw_os_error() == Some(libc::EPERM) {
            NetError::Permission("创建 raw socket 需要 root 权限，请使用 sudo 运行".into())
        } else {
            NetError::Io(e)
        }
    })?;
    socket.set_read_timeout(Some(timeout))?;

    let pid = std::process::id() as u16;
    let dest = SockAddr::from(SocketAddr::V4(SocketAddrV4::new(target, 0)));

    let mut hops = Vec::new();
    let mut seq: u16 = 0;

    for ttl in 1..=max_hops {
        socket.set_ttl_v4(ttl as u32)?;

        let mut addr: Option<IpAddr> = None;
        let mut rtts: Vec<Duration> = Vec::new();
        let mut reached_target = false;

        for _ in 0..probes_per_hop {
            seq = seq.wrapping_add(1);
            let packet = build_echo_request(pid, seq);
            let start = Instant::now();
            socket.send_to(&packet, &dest).map_err(NetError::Io)?;

            let mut buf = [std::mem::MaybeUninit::<u8>::uninit(); 512];
            match socket.recv_from(&mut buf) {
                Ok((n, from)) => {
                    let elapsed = start.elapsed();
                    // SAFETY: recv_from 保证前 n 个元素已被内核写入初始化。
                    let data: Vec<u8> = buf[..n]
                        .iter()
                        .map(|b| unsafe { b.assume_init() })
                        .collect();
                    let from_addr = from.as_socket().map(|s| s.ip());

                    match parse_icmp_response(&data, pid, seq) {
                        Some(ProbeOutcome::TimeExceeded) => {
                            addr = addr.or(from_addr);
                            rtts.push(elapsed);
                        }
                        Some(ProbeOutcome::EchoReply) => {
                            addr = addr.or(from_addr);
                            rtts.push(elapsed);
                            reached_target = true;
                        }
                        // 收到了包但不匹配本次探测的 id/seq（可能是其他探测的
                        // 延迟回包），按本次探测超时处理，不计入统计。
                        None => {}
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                    ) => {}
                Err(e) => return Err(NetError::Io(e)),
            }
        }

        let hostname = match addr {
            Some(IpAddr::V4(v4)) => reverse_dns_ipv4(v4, REVERSE_DNS_TIMEOUT),
            _ => None,
        };

        let best = rtts.iter().min().copied();
        let worst = rtts.iter().max().copied();
        let avg = if rtts.is_empty() {
            None
        } else {
            Some(rtts.iter().sum::<Duration>() / rtts.len() as u32)
        };

        let hop = TraceHop {
            ttl,
            addr,
            hostname,
            sent: probes_per_hop,
            received: rtts.len() as u32,
            best,
            avg,
            worst,
            reached_target,
        };

        on_hop(&hop);
        let reached = hop.reached_target;
        hops.push(hop);

        if reached {
            break;
        }
    }

    Ok(hops)
}

/// 构造 ICMP Echo Request 报文（8 字节头 + 无额外负载），含校验和。
fn build_echo_request(id: u16, seq: u16) -> Vec<u8> {
    let mut packet = vec![0u8; 8];
    packet[0] = 8; // type: Echo Request
    packet[1] = 0; // code
    packet[2] = 0; // checksum（先占位）
    packet[3] = 0;
    packet[4..6].copy_from_slice(&id.to_be_bytes());
    packet[6..8].copy_from_slice(&seq.to_be_bytes());

    let csum = checksum(&packet);
    packet[2..4].copy_from_slice(&csum.to_be_bytes());
    packet
}

/// 标准 Internet 校验和（RFC 1071）。
fn checksum(data: &[u8]) -> u16 {
    let mut sum = 0u32;
    let mut chunks = data.chunks_exact(2);
    for chunk in &mut chunks {
        sum += u16::from_be_bytes([chunk[0], chunk[1]]) as u32;
    }
    if let [last] = chunks.remainder() {
        sum += (*last as u32) << 8;
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

/// 解析收到的原始 IP 包，判断是否是我们这次探测（按 id/seq 匹配）的响应。
///
/// raw ICMP socket 收到的数据包含完整 IP 头（长度由 IHL 决定），之后才是
/// ICMP 报文本体。Time Exceeded 报文的 ICMP 负载里又嵌了一份"原始请求"的
/// IP 头 + 前 8 字节 ICMP 头，用于让探测端识别是哪次探测超时。
fn parse_icmp_response(data: &[u8], expected_id: u16, expected_seq: u16) -> Option<ProbeOutcome> {
    if data.len() < 20 {
        return None;
    }
    let ihl = (data[0] & 0x0f) as usize * 4;
    if data.len() < ihl + 8 {
        return None;
    }
    let icmp = &data[ihl..];
    let icmp_type = icmp[0];

    match icmp_type {
        0 => {
            // Echo Reply：id/seq 直接在本层 ICMP 头里。
            let id = u16::from_be_bytes([icmp[4], icmp[5]]);
            let seq = u16::from_be_bytes([icmp[6], icmp[7]]);
            if id == expected_id && seq == expected_seq {
                Some(ProbeOutcome::EchoReply)
            } else {
                None
            }
        }
        11 => {
            // Time Exceeded：ICMP 头(8字节) + 内层 IP 头 + 内层 ICMP 头前 8 字节。
            let inner_ip_offset = 8;
            if icmp.len() < inner_ip_offset + 20 {
                return None;
            }
            let inner_ihl = (icmp[inner_ip_offset] & 0x0f) as usize * 4;
            let inner_icmp_offset = inner_ip_offset + inner_ihl;
            if icmp.len() < inner_icmp_offset + 8 {
                return None;
            }
            let inner_icmp = &icmp[inner_icmp_offset..];
            let id = u16::from_be_bytes([inner_icmp[4], inner_icmp[5]]);
            let seq = u16::from_be_bytes([inner_icmp[6], inner_icmp[7]]);
            if id == expected_id && seq == expected_seq {
                Some(ProbeOutcome::TimeExceeded)
            } else {
                None
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksum_of_known_packet_is_zero_when_verified() {
        let packet = build_echo_request(1234, 1);
        // 校验和自洽：对包含正确校验和的报文重新计算校验和，结果应为 0。
        assert_eq!(checksum(&packet), 0);
    }

    #[test]
    fn parses_echo_reply_matching_id_and_seq() {
        // 构造一个最小 IPv4 头（20 字节，IHL=5）+ Echo Reply ICMP 头。
        let mut data = vec![0x45u8]; // version=4, IHL=5
        data.extend(vec![0u8; 19]); // 其余 IP 头字段填 0（测试不关心）
        let mut icmp = vec![0u8, 0, 0, 0]; // type=0 (echo reply), code=0, checksum占位
        icmp.extend(1234u16.to_be_bytes());
        icmp.extend(7u16.to_be_bytes());
        data.extend(icmp);

        let outcome = parse_icmp_response(&data, 1234, 7);
        assert!(matches!(outcome, Some(ProbeOutcome::EchoReply)));
    }

    #[test]
    fn parses_time_exceeded_with_embedded_original_request() {
        // 外层 IP 头（20 字节）
        let mut data = vec![0x45u8];
        data.extend(vec![0u8; 19]);

        // 外层 ICMP：type=11 (time exceeded), code=0, checksum(2)=0, unused(4)=0
        data.extend(vec![11u8, 0, 0, 0, 0, 0, 0, 0]);

        // 内层 IP 头（20 字节）
        data.push(0x45);
        data.extend(vec![0u8; 19]);

        // 内层 ICMP 头（我们最初发出的探测包的前 8 字节）
        data.extend(vec![8u8, 0, 0, 0]); // type=8 echo request
        data.extend(5678u16.to_be_bytes());
        data.extend(3u16.to_be_bytes());

        let outcome = parse_icmp_response(&data, 5678, 3);
        assert!(matches!(outcome, Some(ProbeOutcome::TimeExceeded)));
    }

    #[test]
    fn rejects_mismatched_id() {
        let mut data = vec![0x45u8];
        data.extend(vec![0u8; 19]);
        let mut icmp = vec![0u8, 0, 0, 0];
        icmp.extend(1234u16.to_be_bytes());
        icmp.extend(7u16.to_be_bytes());
        data.extend(icmp);

        // 期望 id 不同，应判定为不匹配。
        let outcome = parse_icmp_response(&data, 9999, 7);
        assert!(outcome.is_none());
    }

    #[test]
    fn rejects_truncated_packet() {
        let data = vec![0x45u8, 0, 0];
        assert!(parse_icmp_response(&data, 1, 1).is_none());
    }

    #[test]
    fn loss_pct_computes_percentage_of_dropped_probes() {
        let hop = TraceHop {
            ttl: 1,
            addr: None,
            hostname: None,
            sent: 4,
            received: 3,
            best: None,
            avg: None,
            worst: None,
            reached_target: false,
        };
        assert!((hop.loss_pct() - 25.0).abs() < 0.001);
    }

    #[test]
    fn loss_pct_is_zero_when_nothing_sent() {
        let hop = TraceHop {
            ttl: 1,
            addr: None,
            hostname: None,
            sent: 0,
            received: 0,
            best: None,
            avg: None,
            worst: None,
            reached_target: false,
        };
        assert_eq!(hop.loss_pct(), 0.0);
    }
}
