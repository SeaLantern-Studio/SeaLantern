//! 下载引擎的参数，以及按参数算等待时间的规则。

use std::time::Duration;

use crate::download::failure::Failure;

/// 分段下载的调度参数。
#[derive(Debug, Clone)]
pub(crate) struct SegmentConfig {
    /// 切分后每段的最小字节数；剩余不足两倍时不再切分。
    pub min_segment_size: u64,
    /// 同一区间连续失败（且没有任何进展）多少次后放弃整个任务。
    pub max_attempts: u32,
    /// 重试退避的基础延迟，每次失败翻倍。
    pub retry_base_delay: Duration,
    /// 重试退避的上限。
    pub retry_max_delay: Duration,
    /// 新连接被拒绝后暂停增加连接的基础时长，每次被拒翻倍。
    pub growth_cooldown: Duration,
    /// 暂停增加连接的上限。
    pub max_growth_cooldown: Duration,
    /// 新连接被拒绝几次后，不再尝试提高并发上限。
    pub max_growth_probes: u32,
    /// 连接多久没有收到数据就视为卡住。
    pub stall_timeout: Duration,
}

impl Default for SegmentConfig {
    fn default() -> Self {
        Self {
            min_segment_size: 1024 * 1024,
            max_attempts: 8,
            retry_base_delay: Duration::from_millis(500),
            retry_max_delay: Duration::from_secs(15),
            growth_cooldown: Duration::from_secs(2),
            max_growth_cooldown: Duration::from_secs(30),
            max_growth_probes: 3,
            stall_timeout: Duration::from_secs(30),
        }
    }
}

impl SegmentConfig {
    /// 第 `failures` 次失败后重试前要等多久：服务器给了 `Retry-After` 就照它，
    /// 否则按次数指数退避。
    pub(super) fn retry_delay(&self, failure: &Failure, failures: u32) -> Duration {
        failure
            .retry_after()
            .unwrap_or_else(|| backoff(self.retry_base_delay, self.retry_max_delay, failures))
    }
}

/// 指数退避：`base * 2^(attempt-1)`，不超过 `max`。
pub(super) fn backoff(base: Duration, max: Duration, attempt: u32) -> Duration {
    let exponent = attempt.saturating_sub(1).min(16);
    base.saturating_mul(1 << exponent).min(max)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_and_caps() {
        let base = Duration::from_millis(500);
        let max = Duration::from_secs(4);
        assert_eq!(backoff(base, max, 1), Duration::from_millis(500));
        assert_eq!(backoff(base, max, 2), Duration::from_secs(1));
        assert_eq!(backoff(base, max, 4), Duration::from_secs(4));
        assert_eq!(backoff(base, max, 40), Duration::from_secs(4));
    }
}
