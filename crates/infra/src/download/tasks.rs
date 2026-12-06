//! 分段下载调度。
//!
//! 参考 IDM 的做法逐步建立连接，而不是一开始就把文件切成 N 块同时请求：
//!
//! 1. 先只开一条连接，从头下载整个文件；
//! 2. 每当没有连接正在握手时，把剩余最多的段从中间切开，交给一条新连接；
//! 3. 新连接被拒绝（限流、并发限制等）不算失败：区间并回原连接，并发上限
//!    降到当前连接数，冷却一段时间后再试探；
//! 4. 已建立的连接中途断开时，从断点续传；同一区间连续失败且没有进展超过
//!    `max_attempts` 次，或遇到无法恢复的错误，才判定任务失败。

use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::download::chunk::{DownloadContext, Failure, WorkerEvent, run_segment};
use crate::download::segments::{Release, SegmentId};
use crate::download::status::DownloadError;
use crate::observability;

/// 在后台启动分段下载，结束时把结果写入 `DownloadStatus`。
///
/// - `max_connections`：同时使用的连接数上限
/// - `supports_range`：探测结果；不支持 Range 时只用一条连接，失败后从头重下
pub(super) fn spawn_segmented_download(
    ctx: Arc<DownloadContext>,
    max_connections: usize,
    supports_range: bool,
) {
    tokio::spawn(async move {
        let started = Instant::now();
        let result = Scheduler::new(Arc::clone(&ctx), max_connections, supports_range)
            .run()
            .await;
        let status = &ctx.status;
        match result {
            Ok(()) => {
                let elapsed = started.elapsed().as_millis() as u64;
                observability::download_completed(&ctx.url, ctx.total_size, elapsed);
                tracing::debug!(
                    target: observability::DOWNLOAD_TARGET,
                    url = %ctx.url,
                    peak_connections = ctx.peak_connections.load(std::sync::atomic::Ordering::Relaxed),
                    "segmented download finished"
                );
                status.mark_completed();
            }
            // 取消状态由 DownloadStatus::snapshot 统一呈现。
            Err(DownloadError::Cancelled(_)) => {}
            Err(err) => {
                if !status.cancelled() {
                    observability::download_failed(&ctx.url, &err);
                    status.fail(err.failure(), err.to_string()).await;
                }
            }
        }
    });
}

struct Scheduler {
    ctx: Arc<DownloadContext>,
    supports_range: bool,
    max_connections: usize,
    /// 当前允许的并发连接数，新连接被拒绝时下调。
    ceiling: usize,
    /// 是否还允许切分出新连接。
    growth_enabled: bool,
    /// 新连接被拒绝后，在此之前不再增加连接。
    growth_paused_until: Option<Instant>,
    /// 新连接被拒绝的累计次数。
    rejected_connections: u32,
    workers: JoinSet<()>,
    events_tx: mpsc::UnboundedSender<WorkerEvent>,
    events_rx: mpsc::UnboundedReceiver<WorkerEvent>,
}

impl Scheduler {
    fn new(ctx: Arc<DownloadContext>, max_connections: usize, supports_range: bool) -> Self {
        let max_connections = if supports_range {
            max_connections.max(1)
        } else {
            1
        };
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        Self {
            ctx,
            supports_range,
            max_connections,
            ceiling: max_connections,
            growth_enabled: max_connections > 1,
            growth_paused_until: None,
            rejected_connections: 0,
            workers: JoinSet::new(),
            events_tx,
            events_rx,
        }
    }

    async fn run(mut self) -> Result<(), DownloadError> {
        let cancel = self.ctx.status.cancel_token.clone();
        let result = loop {
            self.dispatch();
            // 段写完时连接可能还在落盘，等所有连接都退出才算完成。
            if self.workers.is_empty() && self.ctx.plan().is_complete() {
                break Ok(());
            }

            let wake = self.next_wake();
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    break Err(DownloadError::Cancelled("download cancelled".to_string()));
                }
                Some(event) = self.events_rx.recv() => {
                    if let Err(err) = self.handle(event) {
                        break Err(err);
                    }
                }
                Some(joined) = self.workers.join_next() => {
                    // 正常退出的连接已经先发出了事件；这里只处理崩溃。
                    if let Err(err) = joined
                        && err.is_panic()
                    {
                        tracing::error!(
                            target: observability::DOWNLOAD_TARGET,
                            event_name = "chunk_thread_crashed",
                            error = %err,
                            "chunk thread crashed"
                        );
                        break Err(DownloadError::Message(format!("download worker crashed: {err}")));
                    }
                }
                _ = sleep_until(wake), if wake.is_some() => {}
            }
        };
        self.workers.abort_all();
        result
    }

    /// 按当前状态分配连接：先补等待中的区间，再视情况切分出新连接。
    fn dispatch(&mut self) {
        let now = Instant::now();
        let ctx = Arc::clone(&self.ctx);
        let mut plan = ctx.plan();

        // 并发按存活的连接任务计：段写完后连接还要落盘、断开才真正退出。
        while self.workers.len() < self.ceiling.max(1) {
            let Some(id) = plan.ready_idle(now) else {
                break;
            };
            let start = plan.start(id);
            self.spawn(id, start);
        }

        if !self.growth_enabled || plan.connecting() > 0 || plan.has_idle() {
            return;
        }
        if let Some(until) = self.growth_paused_until {
            if now < until {
                return;
            }
            // 冷却结束：试探着把上限提高一级。
            self.growth_paused_until = None;
            if self.ceiling < self.max_connections
                && self.rejected_connections <= self.ctx.config.max_growth_probes
            {
                self.ceiling += 1;
            }
        }
        if self.workers.len() < self.ceiling
            && let Some((id, start)) = plan.split_largest(self.ctx.config.min_segment_size)
        {
            self.spawn(id, start);
        }
    }

    fn spawn(&mut self, id: SegmentId, start: u64) {
        let ctx = Arc::clone(&self.ctx);
        let events = self.events_tx.clone();
        self.workers.spawn(run_segment(ctx, id, start, events));
    }

    /// 下一次需要主动检查的时间：等待中的区间到期，或增加连接的冷却结束。
    ///
    /// 只返回将来、且到时确实可能有事可做的时间点，避免空转；其余情况由
    /// 连接事件唤醒。
    fn next_wake(&self) -> Option<Instant> {
        let now = Instant::now();
        let plan = self.ctx.plan();
        let idle = plan
            .next_idle_time()
            .filter(|_| self.workers.len() < self.ceiling.max(1))
            .map(|t| t.max(now));
        let growth = self
            .growth_paused_until
            .filter(|t| self.growth_enabled && *t > now);
        match (idle, growth) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    fn handle(&mut self, event: WorkerEvent) -> Result<(), DownloadError> {
        let WorkerEvent::Failed { id, failure, connected, progressed } = event else {
            // Connected / Finished：回到主循环重新分配即可。
            return Ok(());
        };

        let config = &self.ctx.config;
        let now = Instant::now();
        let mut plan = self.ctx.plan();
        let (pos, end) = (plan.segments[id].pos, plan.segments[id].end);
        let others_connected = plan.connected() - usize::from(connected);

        if matches!(failure, Failure::Io(_)) || (failure.is_permanent() && others_connected == 0) {
            observability::chunk_failed(&self.ctx.url, pos, end, &failure);
            return Err(DownloadError::Failed {
                failure: failure.to_failure(),
                message: failure.to_string(),
            });
        }

        // 不支持 Range 时无法续传，只能从头重下，已计入的进度要扣掉。
        if !self.supports_range && progressed {
            let discarded = plan.rewind(id);
            self.ctx
                .status
                .downloaded
                .fetch_sub(discarded, std::sync::atomic::Ordering::Relaxed);
        }

        // 其他连接都正常、只有这条新连接没连上：服务器在限制并发，不算真正的失败。
        let rejected = !connected && others_connected > 0;
        if rejected {
            self.rejected_connections += 1;
            self.ceiling = others_connected.max(1);
            if matches!(failure, Failure::RangeIgnored { .. }) {
                self.growth_enabled = false;
            }
            let cooldown = failure.retry_after().unwrap_or_else(|| {
                backoff(
                    config.growth_cooldown,
                    config.max_growth_cooldown,
                    self.rejected_connections,
                )
            });
            self.growth_paused_until = Some(now + cooldown);
        }

        // 不支持 Range 时每次都从头开始，写入过数据也不算进展。
        let fresh_start = rejected || (progressed && self.supports_range);
        let failures = if fresh_start {
            1
        } else {
            plan.segments[id].failures + 1
        };
        let delay = failure
            .retry_after()
            .unwrap_or_else(|| backoff(config.retry_base_delay, config.retry_max_delay, failures));
        let release = plan.release(id, fresh_start, now + delay);

        match release {
            Release::Requeued { failures } if failures > config.max_attempts => {
                observability::chunk_failed(&self.ctx.url, pos, end, &failure);
                Err(DownloadError::Failed {
                    failure: failure.to_failure(),
                    message: format!("{failure}; still failing after {} retries", failures - 1),
                })
            }
            _ => {
                observability::chunk_retry(&self.ctx.url, pos, end, &failure, failures);
                Ok(())
            }
        }
    }
}

/// 指数退避：`base * 2^(attempt-1)`，不超过 `max`。
fn backoff(base: Duration, max: Duration, attempt: u32) -> Duration {
    let exponent = attempt.saturating_sub(1).min(16);
    base.saturating_mul(1 << exponent).min(max)
}

async fn sleep_until(deadline: Option<Instant>) {
    if let Some(deadline) = deadline {
        tokio::time::sleep_until(deadline.into()).await;
    }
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
