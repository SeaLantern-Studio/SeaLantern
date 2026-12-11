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
//!
//! 文件大小未知时无法分段，由 `spawn_stream_download` 用一条连接整份下载，
//! 失败后从头重来。

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::download::chunk::{
    DownloadContext, Failure, SegmentConfig, StreamContext, WorkerEvent, run_segment, stream_whole,
};
use crate::download::failure::{DownloadFailure, DownloadFailureKind};
use crate::download::multi::prepare;
use crate::download::ownership::PathClaim;
use crate::download::segments::{Release, SegmentId, SegmentState};
use crate::download::status::{DownloadError, DownloadStatus};
use crate::net::client::{NetClient, RemoteFileInfo};
use crate::observability;

/// 服务器上的文件中途变化时，最多从头重下几次。
const MAX_RESTARTS: u32 = 2;

/// 一次分段下载需要的全部输入。
pub(super) struct SegmentedJob {
    pub client: NetClient,
    pub url: String,
    /// 写入的临时文件（`<目标>.part`），完成后由 `claim` 改名。
    pub path: String,
    pub status: Arc<DownloadStatus>,
    pub config: SegmentConfig,
    /// 探测结果；文件大小必须已知。
    pub remote: RemoteFileInfo,
    /// 同时使用的连接数上限。
    pub max_connections: usize,
    /// 对保存路径的登记，任务结束时注销。
    pub claim: PathClaim,
}

/// 在后台启动分段下载，结束时把结果写入 `DownloadStatus`。
///
/// 不支持 Range 时只用一条连接，失败后从头重下。下载中发现服务器上的
/// 文件变了（大小或内容对不上），重新探测、重建文件，用一条连接从头
/// 重下，避免把两份文件拼在一起；最多 `MAX_RESTARTS` 次。
/// 下载写在临时文件里，成功后改名成目标文件，失败或取消时删除（见 `settle`）。
pub(super) fn spawn_segmented_download(job: SegmentedJob) {
    tokio::spawn(async move {
        let started = Instant::now();
        let SegmentedJob {
            client,
            url,
            path,
            status,
            config,
            mut remote,
            mut max_connections,
            claim,
        } = job;
        let mut restarts = 0;
        let result = loop {
            let ctx = Arc::new(DownloadContext::new(
                client.clone(),
                &url,
                &path,
                remote.total_size,
                Arc::clone(&status),
                config.clone(),
            ));
            #[cfg(test)]
            {
                *status.last_context.lock().unwrap() = Some(Arc::clone(&ctx));
            }
            let result = Scheduler::new(Arc::clone(&ctx), max_connections, remote.supports_range)
                .run()
                .await;
            if result.is_ok() {
                tracing::debug!(
                    target: observability::DOWNLOAD_TARGET,
                    url = %url,
                    peak_connections = ctx.peak_connections.load(Ordering::Relaxed),
                    "segmented download finished"
                );
            }
            let changed = matches!(
                &result,
                Err(err) if err.failure().kind == DownloadFailureKind::FileChanged
            );
            if !changed || restarts >= MAX_RESTARTS {
                break result;
            }
            restarts += 1;
            tracing::warn!(
                target: observability::DOWNLOAD_TARGET,
                url = %url,
                restarts,
                "file on server changed, downloading again from the start with one connection"
            );

            let cancel = status.cancel_token.clone();
            let prepared = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(DownloadError::Cancelled("download cancelled".to_string())),
                prepared = prepare(&client, &url, &path, &config) => prepared,
            };
            match prepared {
                Ok(info) if info.total_size > 0 => remote = info,
                Ok(_) => {
                    break Err(DownloadError::Failed {
                        failure: DownloadFailure::new(DownloadFailureKind::FileChanged),
                        message: "file on server changed and no longer reports its size"
                            .to_string(),
                    });
                }
                Err(err) => break Err(err),
            }
            status.restart(remote.total_size);
            max_connections = 1;
        };
        let result = settle(claim, result).await;
        let total = status.total_size.load(Ordering::Relaxed);
        finish(&status, &url, total, started, result).await;
    });
}

/// 在后台用一条连接整份下载大小未知的文件，失败后从头重来。
///
/// 重试规则与不支持 Range 的分段下载相同：每次失败都计数（从头重下不算
/// 进展），超过 `max_attempts` 次或遇到无法恢复的错误才判定失败。
pub(super) fn spawn_stream_download(ctx: StreamContext, claim: PathClaim) {
    tokio::spawn(async move {
        let started = Instant::now();
        let cancel = ctx.status.cancel_token.clone();
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(DownloadError::Cancelled("download cancelled".to_string())),
            result = stream_with_retry(&ctx) => result,
        };
        let result = settle(claim, result).await;
        let total = ctx.status.downloaded.load(Ordering::Relaxed);
        finish(&ctx.status, &ctx.url, total, started, result).await;
    });
}

async fn stream_with_retry(ctx: &StreamContext) -> Result<(), DownloadError> {
    let config = &ctx.config;
    let mut failures = 0u32;
    loop {
        let mut progressed = false;
        let failure = match stream_whole(ctx, &mut progressed).await {
            Ok(()) => return Ok(()),
            Err(failure) => failure,
        };
        // 每次都从头开始，已计入的进度清零。
        if progressed {
            ctx.status.downloaded.store(0, Ordering::Relaxed);
        }
        failures += 1;
        if failure.is_permanent() || failures > config.max_attempts {
            let message = if failures > 1 {
                format!("{failure}; still failing after {} retries", failures - 1)
            } else {
                failure.to_string()
            };
            return Err(DownloadError::Failed { failure: failure.to_failure(), message });
        }
        observability::request_retry(&ctx.url, failures, &failure);
        let delay = failure
            .retry_after()
            .unwrap_or_else(|| backoff(config.retry_base_delay, config.retry_max_delay, failures));
        tokio::time::sleep(delay).await;
    }
}

/// 处理临时文件：下载成功时改名成目标文件，失败或取消时删除。
///
/// 改名失败（如目标文件正被占用）时下载算作失败。
async fn settle(claim: PathClaim, result: Result<(), DownloadError>) -> Result<(), DownloadError> {
    match result {
        Ok(()) => claim.commit().await.map_err(|err| DownloadError::Failed {
            failure: DownloadFailure::new(DownloadFailureKind::FileWrite),
            message: format!("failed to move the downloaded file into place: {err}"),
        }),
        Err(err) => {
            claim.discard();
            Err(err)
        }
    }
}

/// 把下载结果写入状态。取消状态由 `DownloadStatus::snapshot` 统一呈现。
async fn finish(
    status: &DownloadStatus,
    url: &str,
    total_size: u64,
    started: Instant,
    result: Result<(), DownloadError>,
) {
    match result {
        Ok(()) => {
            let elapsed = started.elapsed().as_millis() as u64;
            observability::download_completed(url, total_size, elapsed);
            status.mark_completed();
        }
        Err(DownloadError::Cancelled(_)) => {}
        Err(err) => {
            if !status.cancelled() {
                observability::download_failed(url, &err);
                status.fail(err.failure(), err.to_string()).await;
            }
        }
    }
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
        // 等连接真正退出（释放文件句柄）再返回，之后才能删除文件。
        self.workers.shutdown().await;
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
        // 不能用 `connected` 来扣：认领到最后几个字节后写文件失败时，这一段
        // 已经标记为 Done，不在 `plan.connected()` 里。
        let counted = plan.segments[id].state == SegmentState::Running { connected: true };
        let others_connected = plan.connected() - usize::from(counted);

        if matches!(failure, Failure::Io(_) | Failure::Changed(_))
            || (failure.is_permanent() && others_connected == 0)
        {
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
                .fetch_sub(discarded, Ordering::Relaxed);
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

        // 服务器对非零起点返回了完整文件，又没有连接能接手（前一段已结束）：
        // 只靠重试会一直收到完整文件。改为接受完整响应、跳过起点之前的字节；
        // Range 已不可靠，也不再切分新连接。
        if failure.is_full_response() && matches!(release, Release::Requeued { .. }) {
            self.ctx.accept_full_response.store(true, Ordering::Relaxed);
            self.growth_enabled = false;
        }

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
    use crate::download::chunk::SegmentConfig;
    use crate::net::NetClient;

    const MB: u64 = 1024 * 1024;

    fn scheduler(total_size: u64) -> Scheduler {
        let client = NetClient::from_config(&Default::default()).unwrap();
        let status = Arc::new(DownloadStatus::new(total_size));
        let ctx = Arc::new(DownloadContext::new(
            client,
            "http://localhost/file",
            "/nonexistent/file",
            total_size,
            status,
            SegmentConfig::default(),
        ));
        Scheduler::new(ctx, 8, true)
    }

    /// 第一段已连上，再切出第二段，返回第二段的编号。
    fn split_once(scheduler: &Scheduler) -> SegmentId {
        let mut plan = scheduler.ctx.plan();
        plan.start(0);
        plan.mark_connected(0);
        plan.split_largest(MB).unwrap().0
    }

    #[test]
    fn write_failure_on_the_last_bytes_fails_the_task() {
        let mut scheduler = scheduler(100);
        {
            let mut plan = scheduler.ctx.plan();
            plan.start(0);
            plan.mark_connected(0);
            assert!(plan.claim(0, 100).finished);
        }
        let failure = Failure::Io(std::io::Error::other("disk full"));
        let event = WorkerEvent::Failed {
            id: 0,
            failure,
            connected: true,
            progressed: true,
        };
        let Err(DownloadError::Failed { failure, .. }) = scheduler.handle(event) else {
            panic!("write failure must fail the task");
        };
        assert_eq!(failure.kind, crate::download::DownloadFailureKind::FileWrite);
    }

    #[test]
    fn a_changed_file_stops_the_round_even_with_other_connections() {
        let mut scheduler = scheduler(10 * MB);
        let second = split_once(&scheduler);
        let failure = Failure::Changed("server now reports 1 bytes".to_string());
        let event = WorkerEvent::Failed {
            id: second,
            failure,
            connected: false,
            progressed: false,
        };
        let Err(err) = scheduler.handle(event) else {
            panic!("a changed file must stop this round");
        };
        assert_eq!(err.failure().kind, DownloadFailureKind::FileChanged);
    }

    #[test]
    fn whole_file_response_with_no_one_to_take_over_is_skipped_ahead() {
        let mut scheduler = scheduler(10 * MB);
        let second = split_once(&scheduler);
        // 第一段写完退出，第二段没有前一段可以并入。
        let first_remaining = scheduler.ctx.plan().segments[0].remaining();
        assert!(scheduler.ctx.plan().claim(0, first_remaining).finished);

        let failure = Failure::RangeIgnored { status: 200 };
        let event = WorkerEvent::Failed {
            id: second,
            failure,
            connected: false,
            progressed: false,
        };
        assert!(scheduler.handle(event).is_ok());
        assert!(scheduler.ctx.accept_full_response.load(Ordering::Relaxed));
        assert!(!scheduler.growth_enabled);
    }

    #[test]
    fn whole_file_response_merges_back_while_the_previous_segment_runs() {
        let mut scheduler = scheduler(10 * MB);
        let second = split_once(&scheduler);

        let failure = Failure::RangeIgnored { status: 200 };
        let event = WorkerEvent::Failed {
            id: second,
            failure,
            connected: false,
            progressed: false,
        };
        assert!(scheduler.handle(event).is_ok());
        assert_eq!(scheduler.ctx.plan().segments[0].end, 10 * MB - 1);
        assert!(!scheduler.ctx.accept_full_response.load(Ordering::Relaxed));
    }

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
