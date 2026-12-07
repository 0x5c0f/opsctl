//! TCP Ping 模块：基于 TCP 连接的连通性测试，适用于 ICMP 被禁用的环境。
//!
//! 行为参照系统 `ping`：按固定间隔发起 N 次 TCP 连接，每次实时产出一条
//! `PingAttempt`（由调用方决定如何展示），结束后可从 `LatencyStats` 取汇总统计。

use crate::error::NetError;
use crate::stats::LatencyStats;
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct PingAttempt {
    pub seq: u32,
    pub target: SocketAddr,
    pub success: bool,
    pub elapsed: Duration,
    /// 失败时的错误描述（连接被拒绝、超时等），成功时为 None。
    pub error: Option<String>,
}

/// 发起一次 TCP 连接探测，不区分"拒绝"和"超时"的具体类别——TCP Ping 只关心
/// "端口当下是否可达"，细分状态留给 `port_check` 模块。
fn ping_once(seq: u32, target: SocketAddr, timeout: Duration) -> PingAttempt {
    let start = Instant::now();
    match TcpStream::connect_timeout(&target, timeout) {
        Ok(_) => PingAttempt {
            seq,
            target,
            success: true,
            elapsed: start.elapsed(),
            error: None,
        },
        Err(e) => PingAttempt {
            seq,
            target,
            success: false,
            elapsed: start.elapsed(),
            error: Some(e.to_string()),
        },
    }
}

/// 运行一轮完整的 TCP Ping：顺序发起 `count` 次探测，每完成一次就通过
/// `on_attempt` 回调交给调用方实时输出；探测之间按 `interval` 等待
/// （最后一次探测后不再等待）。返回聚合统计。
pub fn run<F>(
    target: SocketAddr,
    count: u32,
    interval: Duration,
    timeout: Duration,
    mut on_attempt: F,
) -> Result<LatencyStats, NetError>
where
    F: FnMut(&PingAttempt),
{
    if count == 0 {
        return Err(NetError::Validation("count 必须大于 0".into()));
    }

    let mut stats = LatencyStats::new();

    for seq in 1..=count {
        let attempt = ping_once(seq, target, timeout);
        if attempt.success {
            stats.record_success(attempt.elapsed);
        } else {
            stats.record_failure();
        }
        on_attempt(&attempt);

        if seq < count {
            std::thread::sleep(interval);
        }
    }

    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn pings_open_port_successfully() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            while let Ok((stream, _)) = listener.accept() {
                drop(stream);
            }
        });

        let mut attempts = Vec::new();
        let stats = run(
            addr,
            3,
            Duration::from_millis(10),
            Duration::from_millis(500),
            |a| attempts.push(a.clone()),
        )
        .unwrap();

        assert_eq!(attempts.len(), 3);
        assert_eq!(stats.attempted, 3);
        assert_eq!(stats.succeeded, 3);
        assert_eq!(stats.success_rate(), 100.0);
    }

    #[test]
    fn pings_closed_port_and_reports_failures() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);

        let mut failures = 0;
        let stats = run(
            addr,
            2,
            Duration::from_millis(10),
            Duration::from_millis(300),
            |a| {
                if !a.success {
                    failures += 1;
                }
            },
        )
        .unwrap();

        assert_eq!(failures, 2);
        assert_eq!(stats.succeeded, 0);
        assert_eq!(stats.success_rate(), 0.0);
    }

    #[test]
    fn rejects_zero_count() {
        let addr: SocketAddr = "127.0.0.1:1".parse().unwrap();
        let result = run(
            addr,
            0,
            Duration::from_millis(1),
            Duration::from_millis(1),
            |_| {},
        );
        assert!(result.is_err());
    }
}
