//! opsctl-net: 网络诊断工具集（TCP Ping / 端口测试 / 端口扫描 / 路由追踪）
//!
//! 纯同步实现，不引入异步运行时，与仓库其他 crate 风格一致。

pub mod error;
pub mod hexdump;
pub mod port_check;
pub mod port_scan;
pub mod resolve;
pub mod stats;
pub mod tcp_ping;
pub mod traceroute;

pub use error::NetError;
pub use port_check::{PortCheckResult, PortState, check_tcp, check_udp};
pub use port_scan::{
    PortSpec, ScanProtocol, ScanResult, ScanSummary, export_json as export_scan_json, scan,
};
pub use tcp_ping::{PingAttempt, run as run_tcp_ping};
pub use traceroute::{DEFAULT_PROBES_PER_HOP, TraceHop, run as run_traceroute};
