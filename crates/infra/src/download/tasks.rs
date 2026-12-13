//! 分段下载调度。
//!
//! 参考 IDM 的做法逐步建立连接，而不是一开始就把文件切成 N 块同时请求：
//!
//! 1. 先只用一条连接（第一条请求的响应），从头下载整个文件；
//! 2. 每当没有连接正在握手时，把剩余最多的段从中间切开，交给一条新连接；
//! 3. 新连接被拒绝（限流、并发限制等）不算失败：区间并回原连接，并发上限
//!    降到当前连接数，冷却一段时间后再试探；
//! 4. 已建立的连接中途断开时，从断点续传；同一区间连续失败且没有进展超过
//!    `max_attempts` 次，或遇到无法恢复的错误，才判定任务失败。失败的请求用的
//!    是已经被换掉的客户端（改了代理）时，这次不计数、马上用当前的客户端重试；
//! 5. 新连接还没开始传输就发现服务器上的文件和这一轮不是同一份（412、
//!    ETag 或大小对不上，比如落到了版本不同的镜像节点）：区间并回前一段，
//!    由读着这一轮原有响应的那条连接接着读完，不再加连接（同 Chrome）。没有
//!    连接能接手时这一轮才作废、从头重下。
//!
//! 每条连接都要先拿到连接数名额（见 `limits.rs`）；拿不到就等名额释放，
//! 不算失败。不能续传时（服务器不支持分段，或无法确认各次请求拿到的是
//! 同一份文件）只用一条连接，断线从头重下。
//!
//! 这一轮结束（完成、出错或取消）时发出停止信号，等所有连接把收到的数据
//! 落盘、自己退出后才返回，之后才能删除或改名临时文件。

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;

use crate::download::chunk::{
    DownloadContext, OpenResponse, WorkerEvent, run_segment, uncounted_retry_delay,
};
use crate::download::config::backoff;
use crate::download::failure::{DownloadError, Failure};
use crate::download::limits::{ConnectionLimiter, ConnectionPermit, FirstConnectionWait};
use crate::download::segments::{Release, SegmentId, SegmentState};
use crate::observability;

pub(super) struct Scheduler {
    ctx: Arc<DownloadContext>,
    /// 能否断点续传、多连接；不能时只用一条连接，断线从头重下。
    resumable: bool,
    /// 任务自己的连接数上限；为 `None` 时跟随设置里的单任务连接数。
    connections: Option<usize>,
    /// 当前允许的并发连接数，新连接被拒绝时下调。
    ceiling: usize,
    /// 还能不能切分出新连接：服务器不按范围回应新连接，或新连接拿到的
    /// 版本和这一轮不同之后，不再切分。
    growth_ok: bool,
    /// 新连接被拒绝后，在此之前不再增加连接。
    growth_paused_until: Option<Instant>,
    /// 新连接被拒绝的累计次数。
    rejected_connections: u32,
    limiter: Arc<ConnectionLimiter>,
    server: Arc<str>,
    /// 名额释放或上限变化的通知。
    limit_changes: watch::Receiver<u64>,
    /// 上一次分配时有连接因为拿不到名额没开成。
    blocked: bool,
    /// 没有任何连接、在等名额时的登记（让别的任务的新增连接让路）。
    first_wait: Option<FirstConnectionWait>,
    /// 第一条请求的响应，交给第一段直接读。
    initial: Option<(OpenResponse, ConnectionPermit)>,
    workers: JoinSet<()>,
    events_tx: mpsc::UnboundedSender<WorkerEvent>,
    events_rx: mpsc::UnboundedReceiver<WorkerEvent>,
}

impl Scheduler {
    /// `connections` 是任务自己给的连接数上限（`None` 时用设置里的单任务连接数）；
    /// 不能续传（`resumable` 为假）时只用一条连接，这里统一换成 1。
    pub(super) fn new(
        ctx: Arc<DownloadContext>,
        connections: Option<usize>,
        resumable: bool,
        limiter: Arc<ConnectionLimiter>,
        server: Arc<str>,
        initial: Option<(OpenResponse, ConnectionPermit)>,
    ) -> Self {
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let limit_changes = limiter.subscribe();
        let mut scheduler = Self {
            ctx,
            resumable,
            connections: if resumable { connections } else { Some(1) },
            ceiling: 1,
            growth_ok: true,
            growth_paused_until: None,
            rejected_connections: 0,
            limiter,
            server,
            limit_changes,
            blocked: false,
            first_wait: None,
            initial,
            workers: JoinSet::new(),
            events_tx,
            events_rx,
        };
        scheduler.ceiling = scheduler.max_connections();
        scheduler
    }

    /// 当前的连接数上限（设置改了之后对新连接立刻生效）。
    fn max_connections(&self) -> usize {
        self.limiter.task_max(self.connections)
    }

    /// 拿一个连接数名额；没有任何连接时优先，拿不到就登记在等。
    fn permit(&mut self) -> Option<ConnectionPermit> {
        let first = self.workers.is_empty();
        let task_max = self.max_connections();
        match self.limiter.try_acquire(&self.server, task_max, first) {
            Some(permit) => {
                if first {
                    self.first_wait = None;
                }
                Some(permit)
            }
            None => {
                self.blocked = true;
                if first && self.first_wait.is_none() {
                    self.first_wait = Some(self.limiter.wait_first(&self.server));
                }
                None
            }
        }
    }

    pub(super) async fn run(mut self) -> Result<(), DownloadError> {
        observability::download_started(&self.ctx.url, self.ctx.total_size, self.max_connections());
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
                    break Err(DownloadError::cancelled());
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
                _ = self.limit_changes.changed(), if self.blocked => {}
            }
        };
        // 停止这一轮：连接把收到的数据落盘后自己退出。等它们全部退出（释放
        // 文件句柄）再返回，之后才能删除或改名文件，也不会有迟到的写入。
        self.ctx.stop.cancel();
        self.first_wait = None;
        self.initial = None;
        while self.workers.join_next().await.is_some() {}
        result
    }

    /// 按当前状态分配连接：先补等待中的区间，再视情况切分出新连接。
    fn dispatch(&mut self) {
        let now = Instant::now();
        let ctx = Arc::clone(&self.ctx);
        let mut plan = ctx.plan();
        self.limit_changes.mark_unchanged();
        self.blocked = false;

        // 设置里的连接数改了：没被服务器拒绝过时直接跟上，否则只往下调。
        let max = self.max_connections();
        if self.ceiling > max || self.rejected_connections == 0 {
            self.ceiling = max;
        }

        // 并发按存活的连接任务计：段写完后连接还要落盘、断开才真正退出。
        while self.workers.len() < self.ceiling.max(1) {
            let Some(id) = plan.ready_idle(now) else {
                break;
            };
            // 第一条连接用第一条请求的响应和名额；其余的自己拿名额，拿不到就等。
            let (initial, permit) = match self.initial.take() {
                Some((open, permit)) => (Some(open), permit),
                None => match self.permit() {
                    Some(permit) => (None, permit),
                    None => break,
                },
            };
            let start = plan.start(id);
            self.spawn(id, start, initial, permit);
        }

        let growth_enabled = self.resumable && self.growth_ok && max > 1;
        if !growth_enabled || plan.connecting() > 0 || plan.has_idle() {
            return;
        }
        if let Some(until) = self.growth_paused_until {
            if now < until {
                return;
            }
            // 冷却结束：试探着把上限提高一级。
            self.growth_paused_until = None;
            if self.ceiling < max && self.rejected_connections <= self.ctx.config.max_growth_probes
            {
                self.ceiling += 1;
            }
        }
        if self.workers.len() < self.ceiling
            && plan.can_split(self.ctx.config.min_segment_size)
            && let Some(permit) = self.permit()
            && let Some((id, start)) = plan.split_largest(self.ctx.config.min_segment_size)
        {
            self.spawn(id, start, None, permit);
        }
    }

    fn spawn(
        &mut self,
        id: SegmentId,
        start: u64,
        initial: Option<OpenResponse>,
        permit: ConnectionPermit,
    ) {
        let ctx = Arc::clone(&self.ctx);
        let events = self.events_tx.clone();
        self.workers
            .spawn(run_segment(ctx, id, start, initial, permit, events));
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
            .filter(|t| self.resumable && self.growth_ok && *t > now);
        match (idle, growth) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    fn handle(&mut self, event: WorkerEvent) -> Result<(), DownloadError> {
        let WorkerEvent::Failed {
            id,
            failure,
            connected,
            progressed,
            retry_uncounted,
        } = event
        else {
            // Connected / Finished：回到主循环重新分配即可。
            return Ok(());
        };

        if matches!(failure, Failure::Stopped) {
            return Err(DownloadError::cancelled());
        }

        // 先复制一份上下文的引用再加锁：加锁期间要调用改调度器自身的方法。
        let ctx = Arc::clone(&self.ctx);
        let now = Instant::now();
        let mut plan = ctx.plan();
        let (pos, end) = (plan.segments[id].pos, plan.segments[id].end);
        // 不能用 `connected` 来扣：认领到最后几个字节后写文件失败时，这一段
        // 已经标记为 Done，不在 `plan.connected()` 里。
        let counted = plan.segments[id].state == SegmentState::Running { connected: true };
        let others_connected = plan.connected() - usize::from(counted);

        // 新连接还没开始传输就发现版本不同：前一段的连接读的是这一轮原有的
        // 响应，能接手就让它接着读完，不再加连接；没人能接手才整轮作废。
        if matches!(failure, Failure::Changed(_)) && !connected {
            let failures = plan.segments[id].failures + 1;
            match plan.release(id, failures, now) {
                // 前一条连接接着读（或已经把这一段收回去了），不再加连接。
                Release::Merged { .. } | Release::Finished => {
                    self.growth_ok = false;
                    tracing::debug!(
                        target: observability::DOWNLOAD_TARGET,
                        url = %ctx.url,
                        start = pos,
                        "new connection saw a different version; the previous connection takes over"
                    );
                    return Ok(());
                }
                Release::Requeued { .. } => return Err(self.fail(pos, end, &failure, None)),
            }
        }

        if matches!(failure, Failure::Io(_) | Failure::Changed(_))
            || (failure.is_permanent() && others_connected == 0)
        {
            return Err(self.fail(pos, end, &failure, None));
        }

        // 不能续传时只能从头重下，已计入的进度要扣掉。
        if !self.resumable && progressed {
            let discarded = plan.rewind(id);
            ctx.status
                .downloaded
                .fetch_sub(discarded, Ordering::Relaxed);
        }

        let rejected =
            self.note_rejected(&failure, connected, retry_uncounted, others_connected, now);

        // 不能续传时每次都从头开始，写入过数据也不算进展。
        let fresh_start = rejected || (progressed && self.resumable);
        let previous = if fresh_start {
            0
        } else {
            plan.segments[id].failures
        };
        let (failures, delay) = self.retry_schedule(&failure, previous, retry_uncounted, pos);
        let release = plan.release(id, failures, now + delay);

        // 服务器对非零起点返回了完整文件，又没有连接能接手（前一段已结束）：
        // 只靠重试会一直收到完整文件。改为接受完整响应、跳过起点之前的字节；
        // Range 已不可靠，也不再切分新连接。
        if failure.is_full_response() && matches!(release, Release::Requeued { .. }) {
            ctx.accept_full_response.store(true, Ordering::Relaxed);
            self.growth_ok = false;
        }

        match release {
            Release::Requeued { failures } if failures > ctx.config.max_attempts => {
                Err(self.fail(pos, end, &failure, Some(failures - 1)))
            }
            _ => {
                observability::chunk_retry(&ctx.url, pos, end, &failure, failures);
                Ok(())
            }
        }
    }

    /// 其他连接都正常、只有这条新连接没连上：服务器在限制并发，不算真正的失败。
    /// 是的话把连接数上限降到现有的连接数，冷却一段时间再试着加，返回 `true`。
    /// 失败是旧代理造成的（`retry_uncounted`，连接已经判断好）时，不当成服务器
    /// 在限制。
    fn note_rejected(
        &mut self,
        failure: &Failure,
        connected: bool,
        retry_uncounted: bool,
        others_connected: usize,
        now: Instant,
    ) -> bool {
        if retry_uncounted || connected || others_connected == 0 {
            return false;
        }
        self.rejected_connections += 1;
        self.ceiling = others_connected.max(1);
        if matches!(failure, Failure::RangeIgnored { .. }) {
            self.growth_ok = false;
        }
        let config = &self.ctx.config;
        let cooldown = failure.retry_after().unwrap_or_else(|| {
            backoff(config.growth_cooldown, config.max_growth_cooldown, self.rejected_connections)
        });
        self.growth_paused_until = Some(now + cooldown);
        true
    }

    /// 这次失败之后的连续失败次数和重试前的等待时间；`previous` 是之前连续
    /// 失败的次数（重新开始时为 0）。
    fn retry_schedule(
        &self,
        failure: &Failure,
        previous: u32,
        retry_uncounted: bool,
        pos: u64,
    ) -> (u32, Duration) {
        if retry_uncounted {
            // 用的是改代理之前的客户端、而且是平常会重试的失败：这次不计数，马上
            // 用当前的客户端重试；服务器要求的等待照旧。
            return (previous, uncounted_retry_delay(&self.ctx.url, Some(pos), failure));
        }
        let failures = previous + 1;
        (failures, self.ctx.config.retry_delay(failure, failures))
    }

    /// 放弃这次下载：记一条日志，返回任务错误（`retries` 见 [`Failure::to_error`]）。
    fn fail(&self, pos: u64, end: u64, failure: &Failure, retries: Option<u32>) -> DownloadError {
        observability::chunk_failed(&self.ctx.url, pos, end, failure);
        failure.to_error(retries)
    }
}

async fn sleep_until(deadline: Option<Instant>) {
    if let Some(deadline) = deadline {
        tokio::time::sleep_until(deadline.into()).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::download::DownloadFailureKind;
    use crate::download::config::SegmentConfig;
    use crate::download::response::Validator;
    use crate::download::status::DownloadStatus;
    use crate::net::NetClient;
    use sealantern_contract::download::DownloadConnectionLimits;

    const MB: u64 = 1024 * 1024;

    fn scheduler(total_size: u64) -> Scheduler {
        let client = NetClient::from_config(&Default::default()).unwrap();
        let status = Arc::new(DownloadStatus::for_test(total_size));
        let ctx = Arc::new(DownloadContext::new(
            Arc::new(move || Ok(client.clone())),
            "http://localhost/file",
            "/nonexistent/file".into(),
            total_size,
            status,
            SegmentConfig::default(),
            Validator::default(),
            tokio_util::sync::CancellationToken::new(),
        ));
        let limiter = Arc::new(ConnectionLimiter::new(DownloadConnectionLimits::default()));
        Scheduler::new(ctx, Some(8), true, limiter, Arc::from("localhost:80"), None)
    }

    /// 第一段已连上，再切出第二段，返回第二段的编号。
    fn split_once(scheduler: &Scheduler) -> SegmentId {
        let mut plan = scheduler.ctx.plan();
        plan.start(0);
        plan.mark_connected(0);
        plan.split_largest(MB).unwrap().0
    }

    /// 第一段已写完退出；第二段之前断过线、现在重新发请求（还没连上）：
    /// 没有前一段能接手它。
    fn second_alone(scheduler: &Scheduler) -> SegmentId {
        let second = split_once(scheduler);
        let mut plan = scheduler.ctx.plan();
        plan.mark_connected(second);
        let remaining = plan.segments[0].remaining();
        assert!(plan.claim(0, remaining).finished);
        assert!(matches!(plan.release(second, 1, Instant::now()), Release::Requeued { .. }));
        plan.start(second);
        second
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
            retry_uncounted: false,
        };
        let Err(DownloadError::Failed { failure, .. }) = scheduler.handle(event) else {
            panic!("write failure must fail the task");
        };
        assert_eq!(failure.kind, DownloadFailureKind::FileWrite);
    }

    #[test]
    fn a_new_connection_seeing_another_version_is_taken_over() {
        let mut scheduler = scheduler(10 * MB);
        let second = split_once(&scheduler);
        let failure = Failure::Changed("server reports the file has changed (HTTP 412)".into());
        let event = WorkerEvent::Failed {
            id: second,
            failure,
            connected: false,
            progressed: false,
            retry_uncounted: false,
        };
        assert!(scheduler.handle(event).is_ok(), "前一条连接能接手时不作废这一轮");
        assert_eq!(scheduler.ctx.plan().segments[0].end, 10 * MB - 1, "区间并回前一段");
        assert!(!scheduler.growth_ok, "不再加连接");
    }

    #[test]
    fn a_changed_file_stops_the_round_when_no_one_can_take_over() {
        let mut scheduler = scheduler(10 * MB);
        let second = second_alone(&scheduler);
        let failure = Failure::Changed("server reports the file has changed (HTTP 412)".into());
        let event = WorkerEvent::Failed {
            id: second,
            failure,
            connected: false,
            progressed: false,
            retry_uncounted: false,
        };
        let Err(err) = scheduler.handle(event) else {
            panic!("no one can take over, the round must stop");
        };
        assert_eq!(err.failure().kind, DownloadFailureKind::FileChanged);
    }

    #[test]
    fn different_content_found_after_connecting_stops_the_round() {
        let mut scheduler = scheduler(10 * MB);
        let second = split_once(&scheduler);
        scheduler.ctx.plan().mark_connected(second);
        let failure = Failure::Changed("content at byte 5 differs".into());
        let event = WorkerEvent::Failed {
            id: second,
            failure,
            connected: true,
            progressed: false,
            retry_uncounted: false,
        };
        assert!(scheduler.handle(event).is_err());
    }

    /// 唯一的一段连上后断线（没有别的连接，也没写入数据）。
    fn lone_failure(
        failure: Failure,
        retry_uncounted: bool,
    ) -> (Scheduler, Result<(), DownloadError>) {
        let mut scheduler = scheduler(10 * MB);
        {
            let mut plan = scheduler.ctx.plan();
            plan.start(0);
            plan.mark_connected(0);
        }
        let event = WorkerEvent::Failed {
            id: 0,
            failure,
            connected: true,
            progressed: false,
            retry_uncounted,
        };
        let result = scheduler.handle(event);
        (scheduler, result)
    }

    #[test]
    fn failure_on_an_outdated_client_is_retried_at_once_without_counting() {
        let (scheduler, result) = lone_failure(Failure::Network("connection reset".into()), true);
        assert!(result.is_ok());
        let plan = scheduler.ctx.plan();
        assert_eq!(plan.segments[0].failures, 0, "这次失败不计数");
        assert_eq!(plan.ready_idle(Instant::now()), Some(0), "不等退避，马上可以重试");

        drop(plan);
        let (scheduler, _) = lone_failure(Failure::Network("connection reset".into()), false);
        let plan = scheduler.ctx.plan();
        assert_eq!(plan.segments[0].failures, 1, "没改代理时照常计数");
        assert_eq!(plan.ready_idle(Instant::now()), None, "没改代理时照常退避");
    }

    #[test]
    fn whole_file_response_with_no_one_to_take_over_is_skipped_ahead() {
        let mut scheduler = scheduler(10 * MB);
        let second = second_alone(&scheduler);

        let failure = Failure::RangeIgnored { status: 200 };
        let event = WorkerEvent::Failed {
            id: second,
            failure,
            connected: false,
            progressed: false,
            retry_uncounted: false,
        };
        assert!(scheduler.handle(event).is_ok());
        assert!(scheduler.ctx.accept_full_response.load(Ordering::Relaxed));
        assert!(!scheduler.growth_ok);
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
            retry_uncounted: false,
        };
        assert!(scheduler.handle(event).is_ok());
        assert_eq!(scheduler.ctx.plan().segments[0].end, 10 * MB - 1);
        assert!(!scheduler.ctx.accept_full_response.load(Ordering::Relaxed));
    }
}
