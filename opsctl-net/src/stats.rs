//! 连通性测试的延迟统计（最小/最大/平均/成功率）。

use std::time::Duration;

#[derive(Debug, Default, Clone)]
pub struct LatencyStats {
    samples: Vec<Duration>,
    pub attempted: u32,
    pub succeeded: u32,
}

impl LatencyStats {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_success(&mut self, latency: Duration) {
        self.attempted += 1;
        self.succeeded += 1;
        self.samples.push(latency);
    }

    pub fn record_failure(&mut self) {
        self.attempted += 1;
    }

    pub fn success_rate(&self) -> f64 {
        if self.attempted == 0 {
            return 0.0;
        }
        self.succeeded as f64 / self.attempted as f64 * 100.0
    }

    pub fn min(&self) -> Option<Duration> {
        self.samples.iter().min().copied()
    }

    pub fn max(&self) -> Option<Duration> {
        self.samples.iter().max().copied()
    }

    pub fn avg(&self) -> Option<Duration> {
        if self.samples.is_empty() {
            return None;
        }
        let total: Duration = self.samples.iter().sum();
        Some(total / self.samples.len() as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_stats_over_mixed_results() {
        let mut stats = LatencyStats::new();
        stats.record_success(Duration::from_millis(10));
        stats.record_success(Duration::from_millis(20));
        stats.record_failure();

        assert_eq!(stats.attempted, 3);
        assert_eq!(stats.succeeded, 2);
        assert!((stats.success_rate() - 66.666_6).abs() < 0.01);
        assert_eq!(stats.min(), Some(Duration::from_millis(10)));
        assert_eq!(stats.max(), Some(Duration::from_millis(20)));
        assert_eq!(stats.avg(), Some(Duration::from_millis(15)));
    }

    #[test]
    fn empty_stats_have_no_latency() {
        let stats = LatencyStats::new();
        assert_eq!(stats.success_rate(), 0.0);
        assert_eq!(stats.min(), None);
        assert_eq!(stats.avg(), None);
    }
}
