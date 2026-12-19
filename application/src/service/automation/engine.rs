//! 触发规则和动作执行。

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use chrono::{DateTime, SubsecRound, Utc};
use sealantern_contract::AutomationServiceError;
use sealantern_contract::automation::{
    AutomationAction, AutomationEventKind, AutomationNotice, AutomationRun, BackupWhenRunning,
    ConditionCheck, EventMatcher, ExitCheck, FailureNotice, LoopExit, LoopRound, RunError,
    RunMessage, RunStatus, RunStep, RunTrigger, RunTriggerKind, RunningState, SkipNotice,
    SkipReason, SkippedTrigger, StepStatus, WhenRunning, WhenUnmet,
};
use sealantern_contract::backup::BackupContentType;
use sealantern_feature::server::InstanceDatabase;
use sealantern_feature::server::automation::event::{
    self as events, CompiledMatcher, EventVariables, ParsedLine,
};
use sealantern_feature::server::automation::expr::{self, ConditionOutcome, EvalError, Scopes};
use sealantern_feature::server::automation::store;
use sealantern_feature::server::instance_database_exists;
use tokio::sync::{broadcast, oneshot, watch};

use crate::service::{LogEvent, ServerLifecycleEvent, ServerLifecycleKind};

use super::restore::{StartBlocked, StartPermit};
use super::{
    Active, AutomationHost, CoreAutomationService, FAILURE_NOTICE_INTERVAL, RunCounter, TARGET,
    TaskKey, is_failure, seen_of, storage_error,
};

/// 次数保护的时间窗。
const RATE_WINDOW: chrono::Duration = chrono::Duration::seconds(60);
/// 等待启动完成时检查进程是否还在的间隔。
const READY_PROCESS_CHECK: Duration = Duration::from_secs(2);
/// 备份前停止服务器时，等多久没退出就强制结束。
const BACKUP_STOP_FORCE_AFTER: Duration = Duration::from_secs(60);
/// 一段记录最多保存的行数，超出的丢弃，避免长时间记录撑大数据库。
const RECORDING_MAX_LINES: usize = 10_000;
/// 结束记录时再收这么久还在路上的日志（日志落库后才广播，每 100 毫秒一批）。
/// 不能更长：之后的动作产生的输出不该算进这段记录。
const RECORDING_DRAIN: Duration = Duration::from_millis(200);

/// 进程状态变化对应的事件和变量。
pub(super) fn lifecycle_event(kind: &ServerLifecycleKind) -> (AutomationEventKind, EventVariables) {
    match kind {
        ServerLifecycleKind::Started => (AutomationEventKind::ServerStarted, EventVariables::new()),
        ServerLifecycleKind::Stopped => (AutomationEventKind::ServerStopped, EventVariables::new()),
        ServerLifecycleKind::Crashed { exit_code } => (
            AutomationEventKind::ServerCrashed,
            EventVariables::from([(
                events::CRASH_EXIT_CODE.to_owned(),
                exit_code.map(|code| code.to_string()).unwrap_or_default(),
            )]),
        ),
    }
}

pub(super) fn event_trigger(event: AutomationEventKind, variables: EventVariables) -> RunTrigger {
    RunTrigger {
        kind: RunTriggerKind::Event,
        event: Some(event),
        variables,
        scheduled_at: None,
        planned_at: None,
    }
}

/// 记进执行记录的时间。截到毫秒，和数据库里存的一致：页面按开始时间找某一次执行
/// （点开提醒、通知时），内存里的和库里读出来的要一模一样。
pub(super) fn record_time() -> DateTime<Utc> {
    Utc::now().trunc_subsecs(3)
}

/// 触发的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Accepted {
    Started,
    Queued,
    Skipped,
    /// 任务已停用，自动触发直接忽略。
    Ignored,
}

pub(super) fn schedule_trigger() -> RunTrigger {
    RunTrigger {
        kind: RunTriggerKind::Schedule,
        event: None,
        variables: BTreeMap::new(),
        scheduled_at: None,
        planned_at: None,
    }
}

/// 计划时间 `at` 准点的定时触发。
pub(super) fn planned_trigger(at: DateTime<Utc>) -> RunTrigger {
    RunTrigger {
        planned_at: Some(at),
        ..schedule_trigger()
    }
}

/// 补跑错过的时间点 `at`。`scheduled_at` 只用来在详情里写出原本的触发时间；补跑不另加标签，
/// 记录上和准点的定时执行一样。
pub(super) fn catch_up_trigger(at: DateTime<Utc>) -> RunTrigger {
    RunTrigger {
        scheduled_at: Some(at),
        planned_at: Some(at),
        ..schedule_trigger()
    }
}

pub(super) fn manual_trigger() -> RunTrigger {
    RunTrigger {
        kind: RunTriggerKind::Manual,
        event: None,
        variables: BTreeMap::new(),
        scheduled_at: None,
        planned_at: None,
    }
}

/// 触发的来源，决定适用哪些规则。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TriggerMode {
    /// 定时、事件：受次数保护、运行中跳过或排队、排队上限，计入总执行次数。
    Auto,
    /// 补跑错过的定时：条数已由补跑设置限定，所以不受次数保护，正在执行时总是排队；
    /// 计入总执行次数。
    CatchUp,
    /// 手动执行：不受次数保护，不计入总执行次数。正在执行时和界面一致：设成排队等待、
    /// 队列没满才排到后面，否则报错（不记未执行，是用户自己点的）。
    Manual,
}

enum Decision {
    Start(CancelSignal),
    Queue,
    Skip(SkipReason, Option<u32>),
    Ignore,
    /// 手动执行时排不进去，原样报给调用方。
    Reject(AutomationServiceError),
}

/// 会停下来等一阵的步骤（等待、监听、启停服务器、备份）。
fn blocks(action: &AutomationAction) -> bool {
    matches!(
        action,
        AutomationAction::Wait { .. }
            | AutomationAction::Listen { .. }
            | AutomationAction::Start { .. }
            | AutomationAction::Stop { .. }
            | AutomationAction::Restart { .. }
            | AutomationAction::Backup { .. }
    )
}

/// 一次执行刚开始时的进度；任务没有动作时为空（读文件时会检查，这里只是兜底）。
/// 排队数不在这里记，读的时候按队列长度填（`task_view`）。
fn initial_progress(actions: &[AutomationAction], run_id: &str) -> Option<RunningState> {
    actions.first().map(|action| RunningState {
        run_id: run_id.to_owned(),
        step: 1,
        total: AutomationAction::count(actions),
        action: action.snapshot(),
        round: None,
        queued: 0,
        cancellable: true,
    })
}

pub(super) fn new_run(
    task_id: &str,
    task_name: &str,
    trigger: RunTrigger,
    now: DateTime<Utc>,
    queued: bool,
) -> AutomationRun {
    AutomationRun {
        id: uuid::Uuid::new_v4().to_string(),
        task_id: task_id.to_owned(),
        task_name: task_name.to_owned(),
        task_deleted: false,
        trigger,
        queued_at: queued.then_some(now),
        started_at: now,
        finished_at: None,
        status: if queued {
            RunStatus::Queued
        } else {
            RunStatus::Running
        },
        error: None,
        steps: Vec::new(),
        recordings: Vec::new(),
        missed: Vec::new(),
        missed_over: None,
    }
}

/// 一段动作执行完之后怎么继续。
enum Flow {
    /// 接着执行下一步。
    Next,
    /// “跳出循环”：结束最内层的循环。
    BreakLoop,
    /// “下一轮”：结束最内层循环的这一轮。
    NextRound,
    /// “结束”动作：立即结束，记为成功或失败。
    End {
        success: bool,
        /// 「结束」动作是第几步。
        step: u32,
    },
    Failed(RunError),
    Cancelled,
}

/// 一个动作的结果。
enum StepResult {
    Done(Option<RunMessage>),
    Skipped(RunMessage),
    Failed(RunMessage),
    End(bool),
    Cancelled,
    /// 监听结束：匹配到时带上事件的变量，接着执行对应分支。
    Listened(Option<EventVariables>, RunMessage),
    /// 判断完：按结果执行对应分支。
    Decided(ConditionOutcome),
    Break,
    NextRound,
}

/// 循环是怎么结束的。
enum LoopEnd {
    /// 没设退出条件，跑满了。
    Finished,
    /// 满足退出条件（第几轮、开始前还是结束后）。
    ExitMet { round: u32, before: bool },
    /// 被“跳出循环”打断。
    Broken { round: u32 },
    /// 设了退出条件，跑满还没满足。
    ExitUnmet,
}

/// 循环的一轮怎么结束。`checks` 是这一轮判断过的退出条件（没判断为空）。
enum RoundOutcome {
    /// 接着下一轮。
    Next { checks: Option<Vec<ConditionCheck>> },
    /// 循环到此结束。
    Ended {
        end: LoopEnd,
        checks: Option<Vec<ConditionCheck>>,
    },
    /// 里面的某一步结束了整次执行（失败、结束任务、取消）。
    Stopped(Flow),
    /// 退出条件算不出来。
    Error(EvalError),
}

/// 监听用的订阅。紧跟在发送命令后面的监听在命令发出前就订阅好。
struct Subscriptions {
    logs: broadcast::Receiver<LogEvent>,
    lifecycle: broadcast::Receiver<ServerLifecycleEvent>,
}

/// 正在进行的一段记录。
struct Recording {
    stop: oneshot::Sender<()>,
    task: tokio::task::JoinHandle<Vec<String>>,
}

impl Recording {
    fn start(mut logs: broadcast::Receiver<LogEvent>, server_id: String) -> Self {
        let (stop, mut stopped) = oneshot::channel();
        let task = tokio::spawn(async move {
            let mut lines = Vec::new();
            // 和控制台看到的一样全记：服务器的输出和软件的说明行（这个任务和别的任务的）都记，
            // 不然录下来的输出可能看不出是谁发的命令引起的
            let keep = |event: LogEvent, lines: &mut Vec<String>| {
                if event.instance_id == server_id && lines.len() < RECORDING_MAX_LINES {
                    lines.push(event.line.line);
                }
            };
            loop {
                tokio::select! {
                    _ = &mut stopped => break,
                    event = logs.recv() => match event {
                        Ok(event) => keep(event, &mut lines),
                        Err(broadcast::error::RecvError::Lagged(_)) => {}
                        Err(broadcast::error::RecvError::Closed) => return lines,
                    },
                }
            }
            let drain_until = tokio::time::Instant::now() + RECORDING_DRAIN;
            while let Ok(Ok(event)) = tokio::time::timeout_at(drain_until, logs.recv()).await {
                keep(event, &mut lines);
            }
            lines
        });
        Self { stop, task }
    }

    async fn finish(self) -> Vec<String> {
        let _ = self.stop.send(());
        self.task.await.unwrap_or_default()
    }
}

impl<H: AutomationHost> CoreAutomationService<H> {
    /// 触发一次，适用的规则见 [`TriggerMode`]。
    /// `version` 是处理到期时间时算这些时间点用的定时定义版本：之后定义变过（停用、改定时）
    /// 就不再按旧定义触发。
    pub(super) async fn trigger(
        &self,
        key: &TaskKey,
        trigger: RunTrigger,
        mode: TriggerMode,
        version: Option<u64>,
    ) -> Result<Accepted, AutomationServiceError> {
        let task_id = key.task_id.as_str();
        let server_id = key.server_id.as_str();
        let manual = mode == TriggerMode::Manual;
        let auto = mode == TriggerMode::Auto;
        let now = record_time();
        // 总执行次数：只记已经开始执行的（数据库里的），排队中的不计数但占名额。
        // 内存里第一次用到时从数据库读，之后在锁里加，避免两次触发同时读到旧的次数
        let started_in_database = if manual {
            0
        } else {
            self.started_count(key).await?
        };
        let counter = self.run_counter(key);
        let (decision, dir, run, quota_used_up, epoch) = {
            let mut runtime = self.runtime.lock().await;
            let slot = runtime
                .tasks
                .get_mut(key)
                .filter(|slot| slot.accepts_triggers())
                .ok_or(AutomationServiceError::TaskNotFound)?;
            let settings = slot.entry.settings.clone();
            let used = slot.quota_used(started_in_database);
            let full = settings.max_runs.is_some_and(|max| used >= max);
            // 正在恢复备份：不开始新的执行（见 `restore`）。补跑的会记成错过
            let restoring = self.is_restoring(server_id);
            let outdated = version.is_some_and(|version| version != slot.schedule_version);
            // 自动触发要任务启用着；因次数用完停用的，只处理已经占了名额的定时计划时间
            let accepts_auto =
                slot.entry.enabled || (slot.quota_stopped && trigger.planned_at.is_some());
            let decision = if restoring && manual {
                Decision::Reject(AutomationServiceError::ServerRestoring)
            } else if restoring
                || outdated
                || (!manual && (!accepts_auto || full))
                || slot.entry.actions.is_empty()
            {
                Decision::Ignore
            } else {
                while slot
                    .recent
                    .front()
                    .is_some_and(|at| *at <= now - RATE_WINDOW)
                {
                    slot.recent.pop_front();
                }
                if auto && slot.recent.len() as u32 >= settings.rate_limit_per_minute {
                    Decision::Skip(SkipReason::RateLimit, Some(settings.rate_limit_per_minute))
                } else if slot.active.is_some() {
                    match (mode, settings.when_running) {
                        (TriggerMode::CatchUp, _) => Decision::Queue,
                        _ if mode == TriggerMode::Manual && slot.can_enqueue() => Decision::Queue,
                        (TriggerMode::Manual, WhenRunning::Skip) => {
                            Decision::Reject(AutomationServiceError::TaskRunning)
                        }
                        (TriggerMode::Manual, WhenRunning::Queue) => {
                            Decision::Reject(AutomationServiceError::QueueFull)
                        }
                        (TriggerMode::Auto, WhenRunning::Skip) => {
                            Decision::Skip(SkipReason::Running, None)
                        }
                        (TriggerMode::Auto, WhenRunning::Queue) if !slot.can_enqueue() => {
                            Decision::Skip(SkipReason::QueueFull, Some(settings.queue_limit))
                        }
                        (TriggerMode::Auto, WhenRunning::Queue) => Decision::Queue,
                    }
                } else {
                    let run = new_run(task_id, &slot.entry.name, trigger.clone(), now, false);
                    match initial_progress(&slot.entry.actions, &run.id) {
                        Some(progress) => {
                            let (active, signal) = Active::new(progress, run);
                            slot.active = Some(active);
                            Decision::Start(signal)
                        }
                        None => Decision::Ignore,
                    }
                }
            };
            let run = match &decision {
                Decision::Start(_) => slot.active.as_ref().map(|active| active.run.clone()),
                Decision::Queue => {
                    let run = new_run(task_id, &slot.entry.name, trigger.clone(), now, true);
                    slot.queue.push_back(run.clone());
                    Some(run)
                }
                _ => None,
            };
            if auto && matches!(decision, Decision::Start(_) | Decision::Queue) {
                slot.recent.push_back(now);
            }
            if !manual && matches!(decision, Decision::Start(_)) {
                slot.started = Some(slot.started.unwrap_or(started_in_database) + 1);
            }
            // 接受的正好是最后一个名额：自动停用。已经排队的照样执行，它们入队时就占了名额，
            // 本来就算在总次数里
            let quota_used_up = !manual
                && matches!(decision, Decision::Start(_) | Decision::Queue)
                && settings
                    .max_runs
                    .is_some_and(|max| slot.quota_used(started_in_database) >= max);
            // 和清零在同一把锁里读：这次开始、用完次数，是在哪次清零之后（见 `RunCounter`）
            (decision, slot.dir.clone(), run, quota_used_up, counter.epoch())
        };

        let accepted = match decision {
            Decision::Ignore => return Ok(Accepted::Ignored),
            Decision::Reject(error) => return Err(error),
            Decision::Skip(reason, limit) => {
                self.record_skip(key, &dir, trigger, reason, limit, now)
                    .await?;
                self.changed(server_id, task_id);
                return Ok(Accepted::Skipped);
            }
            Decision::Start(cancel) => {
                if let Some(run) = run {
                    // 写下执行记录是执行的一部分：等这次执行把记录（自动触发连同次数、计划时间）
                    // 写下再返回。返回「已开始」时确实开始了，页面刷新看到的就是新的次数，处理
                    // 到期时间时也认得出这个计划时间已经开始了
                    let (done, outcome) = oneshot::channel();
                    let ticket = StartTicket {
                        count: (!manual).then(|| CountTicket { counter: counter.clone(), epoch }),
                        done: Some(done),
                    };
                    self.spawn_run(key.clone(), run, cancel, ticket);
                    match outcome.await {
                        Ok(StartOutcome::Started) => {}
                        Ok(StartOutcome::RecordFailed) => {
                            return Err(AutomationServiceError::RecordFailed);
                        }
                        // 没开始就结束了（执行没派出去、任务刚被移走、服务器正在恢复备份）：
                        // 自动的当成没接受（补跑的记成错过），手动的说清楚
                        _ if !manual => return Ok(Accepted::Ignored),
                        _ if self.is_restoring(server_id) => {
                            return Err(AutomationServiceError::ServerRestoring);
                        }
                        _ => return Err(AutomationServiceError::TaskNotFound),
                    }
                }
                Accepted::Started
            }
            Decision::Queue => {
                // 排队的定时计划时间记成「待开始」：之后检查到的时间点越过它，软件退出时
                // 排队没了，重新启动后还认得出它没开始，按规则重算。记不下时不排，免得重启后
                // 既不执行也不重算
                if let (Some(at), Some(run)) = (trigger.planned_at, &run) {
                    let marked = match self.database(&dir).await {
                        Ok(database) => store::mark_pending(&database, task_id, at)
                            .await
                            .map_err(storage_error),
                        Err(error) => Err(error),
                    };
                    if let Err(error) = marked {
                        let mut runtime = self.runtime.lock().await;
                        if let Some(slot) = runtime.tasks.get_mut(key) {
                            let before = slot.queue.len();
                            slot.queue.retain(|queued| queued.id != run.id);
                            // 已经开始了（记成已开始）就算排上了
                            if slot.queue.len() < before {
                                drop(runtime);
                                self.changed(server_id, task_id);
                                return Err(error);
                            }
                        }
                    }
                }
                Accepted::Queued
            }
        };

        if quota_used_up {
            self.auto_disable(key, epoch).await;
        }
        self.changed(server_id, task_id);
        Ok(accepted)
    }

    /// 数据库里记的已经开始执行的次数。
    pub(super) async fn started_count(&self, key: &TaskKey) -> Result<u32, AutomationServiceError> {
        let dir = {
            let runtime = self.runtime.lock().await;
            match runtime.tasks.get(key) {
                Some(slot) if slot.started.is_some() => return Ok(0),
                Some(slot) => slot.dir.clone(),
                None => return Err(AutomationServiceError::TaskNotFound),
            }
        };
        if !instance_database_exists(&dir) {
            return Ok(0);
        }
        let database = self.database(&dir).await?;
        Ok(store::counters(&database, &key.task_id)
            .await
            .map_err(storage_error)?
            .run_count)
    }

    /// 一次执行开始：执行记录、自动触发的次数（内存里已经在锁里加过）、计划时间记成已开始，
    /// 在同一次写入里记下（[`store::start_run`]）。`count` 的清零代号和现在的不一样时，这次算
    /// 清零之前的，次数不再加（见 [`RunCounter`]）。
    pub(super) async fn commit_start(
        &self,
        database: &InstanceDatabase,
        run: &AutomationRun,
        count: Option<&CountTicket>,
    ) -> StartOutcome {
        let _serial = match count {
            Some(count) => Some(count.counter.serial.lock().await),
            None => None,
        };
        let counted = count.is_some_and(|count| count.counter.epoch() == count.epoch);
        match store::start_run(database, run, counted).await {
            Ok(store::StartRecord::Recorded) => StartOutcome::Started,
            Ok(store::StartRecord::Removed) => StartOutcome::Removed,
            Err(error) => {
                tracing::error!(target: TARGET, task_id = run.task_id, error = %error, "failed to record the start of a run; it will not run");
                StartOutcome::RecordFailed
            }
        }
    }

    /// 总执行次数用完后自动停用（[`store::mark_quota_stop`]，和用户停用区分）。这一次照常执行，
    /// 排队的也不移出：它们入队时就占了名额，退出后重新启动也照样按规则处理（`Slot::quota_stopped`）；
    /// 只是不再接受新的自动触发。`epoch` 是用完次数时的清零代号（见 [`RunCounter`]）。
    pub(super) async fn auto_disable(&self, key: &TaskKey, epoch: u64) {
        let _sync = self.sync_lock.lock().await;
        let counter = self.run_counter(key);
        // 内存里知道的文件版本和磁盘上的对不上（外面改过、还没读到）时，先读一遍再判断，只读一次
        let mut reloaded = false;
        let mut marked = false;
        let result = loop {
            // 用完次数之后、拿到 `sync_lock` 之前，可能保存过、重新读过文件：改了次数、改成不限、
            // 重新启用都会清零（代号变了），停用了就不用再停。这些情况都不再停用
            let (revision, dir) = {
                let runtime = self.runtime.lock().await;
                match runtime.tasks.get(key) {
                    Some(slot)
                        if counter.epoch() == epoch
                            && slot.entry.enabled
                            && slot.entry.settings.max_runs.is_some() =>
                    {
                        (slot.file.revision.clone(), slot.dir.clone())
                    }
                    _ => return,
                }
            };
            // 先在库里标上「因次数用完停用」再改文件：改完文件、记下停用之前退出，重新启动时也
            // 认得出不是用户停用的，已经占了名额的照样处理。标不上就不停用（和文件写不进去一样）
            if !marked {
                let result = match self.database(&dir).await {
                    Ok(database) => store::mark_quota_stop(&database, &key.task_id)
                        .await
                        .map_err(storage_error),
                    Err(error) => Err(error),
                };
                if let Err(error) = result {
                    tracing::warn!(target: TARGET, task_id = key.task_id, error = %error, "failed to mark the task as stopped by max runs; it stays enabled with no runs left");
                    return;
                }
                marked = true;
            }
            // 按内存里知道的版本改：磁盘上是外面刚改的新规则时，不拿旧的决定去改它
            match self
                .rewrite_task(key, Some(revision.as_str()), |entry| entry.enabled = false)
                .await
            {
                Err(AutomationServiceError::FileChanged) if !reloaded => {
                    reloaded = true;
                    if let Err(error) = self.sync_server_locked(&key.server_id, &dir).await {
                        tracing::warn!(target: TARGET, task_id = key.task_id, error = %error, "failed to reload the task before disabling it after max runs");
                        return;
                    }
                }
                other => break other,
            }
        };
        let stopped = {
            let mut runtime = self.runtime.lock().await;
            match (runtime.tasks.get_mut(key), result) {
                (Some(slot), Ok((_, entry, file))) => {
                    slot.file = file;
                    slot.entry.enabled = false;
                    slot.next_due = None;
                    slot.quota_stopped = true;
                    Some((slot.dir.clone(), seen_of(&entry)))
                }
                // 文件写不进去（太大、改坏了、没权限）：内存里也不改成停用，和文件保持一致——
                // 不然下次读文件会当成在外面改回了启用，清零后接着执行。次数已经用完，之后的
                // 自动触发照样被忽略，不会超过总执行次数
                (_, Err(error)) => {
                    tracing::warn!(target: TARGET, task_id = key.task_id, error = %error, "failed to disable task after max runs; it stays enabled with no runs left");
                    None
                }
                (None, Ok(_)) => None,
            }
        };
        // 马上记下看到的停用（留着上面的标记）：软件关着时任务文件被改回启用，下次读到时照样
        // 重新计数；没被改的，重新启动后接着处理已经占了名额的
        if let Some((dir, seen)) = stopped {
            let recorded = match self.database(&dir).await {
                Ok(database) => store::record_seen(&database, &key.task_id, seen, false)
                    .await
                    .map_err(storage_error),
                Err(error) => Err(error),
            };
            if let Err(error) = recorded {
                tracing::warn!(target: TARGET, task_id = key.task_id, error = %error, "failed to record that the task was disabled");
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn record_skip(
        &self,
        key: &TaskKey,
        dir: &std::path::Path,
        trigger: RunTrigger,
        reason: SkipReason,
        limit: Option<u32>,
        now: DateTime<Utc>,
    ) -> Result<(), AutomationServiceError> {
        let (task_id, server_id) = (key.task_id.as_str(), key.server_id.as_str());
        // 这期间任务被删了（或正在删）：不再记，否则「已删除」的任务又多出一条没标记的记录
        let Some((task_name, system)) = ({
            let runtime = self.runtime.lock().await;
            runtime
                .tasks
                .get(key)
                .filter(|slot| !slot.deleting)
                .map(|slot| {
                    (slot.entry.name.clone(), slot.entry.settings.skip_notice == SkipNotice::System)
                })
        }) else {
            return Ok(());
        };
        let skip = SkippedTrigger {
            id: uuid::Uuid::new_v4().to_string(),
            task_id: task_id.to_owned(),
            task_name: task_name.clone(),
            task_deleted: false,
            at: now,
            reason,
            limit,
            trigger,
        };
        let database = self.database(dir).await?;
        let keep = self.host.skip_keep().await;
        store::record_skip(&database, &skip, keep)
            .await
            .map_err(storage_error)?;
        // 上次查看之后第一次没执行才提醒，之后只累计次数
        let counters = store::counters(&database, task_id)
            .await
            .map_err(storage_error)?;
        if counters.skipped_unseen == 1 {
            self.notices.send(AutomationNotice::Skipped {
                server_id: server_id.to_owned(),
                task_id: task_id.to_owned(),
                task_name,
                skip,
                system,
            });
        }
        Ok(())
    }

    fn spawn_run(
        &self,
        key: TaskKey,
        run: AutomationRun,
        cancel: CancelSignal,
        ticket: StartTicket,
    ) {
        let Some(service) = self.me.upgrade() else {
            return;
        };
        tokio::spawn(async move { service.execute(key, run, cancel, ticket).await });
    }

    /// 执行一次，结束后接着开始队列里的下一次（见 [`StartTicket`]）。
    ///
    /// 写下执行记录是执行的一部分：开始时先把执行记录、次数和计划时间一起记进数据库
    /// （[`Self::commit_start`]），记下了才执行动作。记不下时一步都不做，记成失败；
    /// 用户已经从队列里移出的不执行，也不留记录。
    async fn execute(
        self: Arc<Self>,
        key: TaskKey,
        mut run: AutomationRun,
        cancel: CancelSignal,
        ticket: StartTicket,
    ) {
        let (task_id, server_id) = (key.task_id.as_str(), key.server_id.as_str());
        let StartTicket { count, done } = ticket;
        // 恢复备份时等这次执行结束（取消后收尾、记录写完）才替换文件，见 `restore`。
        // 恢复已经在等或者已经开始：这次不开始（一步都没做、次数也没加），也不等，
        // 不然触发的一方（可能拿着门在处理到期时间）和恢复互相等
        let Ok(_gate) = self.restore_gate(server_id).try_read_owned() else {
            if let Some(slot) = self.runtime.lock().await.tasks.get_mut(&key)
                && slot
                    .active
                    .as_ref()
                    .is_some_and(|active| active.run.id == run.id)
            {
                slot.active = None;
                slot.started = None;
            }
            tracing::info!(target: TARGET, task_id, "run dropped because the server is restoring a backup");
            if let Some(done) = done {
                let _ = done.send(StartOutcome::NotStarted);
            }
            self.changed(server_id, task_id);
            return;
        };
        // 开始时取一份动作和设置：执行中改了任务，这一次照旧按开始时的跑完，下一次才用新的
        let Some((dir, actions, settings)) = ({
            let runtime = self.runtime.lock().await;
            runtime.tasks.get(&key).map(|slot| {
                (slot.dir.clone(), slot.entry.actions.clone(), slot.entry.settings.clone())
            })
        }) else {
            if let Some(done) = done {
                let _ = done.send(StartOutcome::NotStarted);
            }
            return;
        };

        let database = match self.database(&dir).await {
            Ok(database) => Some(database),
            Err(error) => {
                tracing::error!(target: TARGET, task_id, error = %error, "run will not be recorded");
                None
            }
        };
        let outcome = match &database {
            Some(database) => self.commit_start(database, &run, count.as_ref()).await,
            None => StartOutcome::RecordFailed,
        };
        if outcome != StartOutcome::Started
            && let Some(count) = &count
        {
            // 次数没加上：内存里在锁里加的也退回去（中间清零过的不动）
            let mut runtime = self.runtime.lock().await;
            if count.counter.epoch() == count.epoch
                && let Some(slot) = runtime.tasks.get_mut(&key)
            {
                slot.started = slot.started.map(|started| started.saturating_sub(1));
            }
        }
        // 记下了（或者确定不执行）才让触发的一方返回：之后它记下处理进度，软件这时退出的话，
        // 重新算错过时认得出这个计划时间已经开始执行过；手动执行的按结果告诉用户
        if let Some(done) = done {
            let _ = done.send(outcome);
        }
        if outcome != StartOutcome::Removed {
            self.run_recorded(&key, &mut run, cancel, database, &actions, &settings, outcome)
                .await;
        }
        self.start_next(&key).await;
    }

    /// 执行一次的动作，结束时写下结果、发失败提醒。`outcome` 是开始时写记录的结果：没写下的
    /// 一步都不做，记成失败。
    #[allow(clippy::too_many_arguments)]
    async fn run_recorded(
        &self,
        key: &TaskKey,
        run: &mut AutomationRun,
        cancel: CancelSignal,
        database: Option<InstanceDatabase>,
        actions: &[AutomationAction],
        settings: &sealantern_contract::automation::AutomationSettings,
        outcome: StartOutcome,
    ) {
        let (task_id, server_id) = (key.task_id.as_str(), key.server_id.as_str());
        let committed = outcome == StartOutcome::Started;
        let mut context = Execution {
            service: self,
            key,
            task_id,
            server_id,
            database: database.clone(),
            cancel: cancel.receiver,
            for_restore: cancel.for_restore.clone(),
            skipped_any: false,
            early: None,
            listen_next: false,
            recording: None,
            task_name: run.task_name.clone(),
            language: self.host.language().await,
            scopes: Scopes::new(run.trigger.variables.clone()),
            rounds: Vec::new(),
            last_saved: committed.then(std::time::Instant::now),
            tails: vec![true],
            last_step: false,
        };
        if committed {
            context.publish(run).await;
        }
        let mut flow = if committed {
            context.run_list(run, actions, 1).await
        } else {
            Flow::Failed(RunError {
                step: None,
                message: RunMessage::new("record_failed"),
            })
        };
        // 接受了取消、而正在执行的那一步刚好做完就到了结尾：照样算取消，不因为后面没有步骤了
        // 就记成成功（最后一步处在不能中途停的阶段时，取消请求会被拒绝，到不了这里）
        if context.cancelled()
            && matches!(
                flow,
                Flow::Next | Flow::BreakLoop | Flow::NextRound | Flow::End { success: true, .. }
            )
        {
            flow = Flow::Cancelled;
        }
        // 没有「结束记录」的记录在任务结束时结束
        if let Some(recording) = context.recording.take() {
            run.recordings.push(recording.finish().await);
        }

        let now = record_time();
        run.finished_at = Some(now);
        (run.status, run.error) = match flow {
            // 跳出循环、下一轮只会出现在循环里（保存时检查），到不了这里
            Flow::Next | Flow::BreakLoop | Flow::NextRound | Flow::End { success: true, .. }
                if context.skipped_any =>
            {
                (RunStatus::SucceededWithSkips, None)
            }
            Flow::Next | Flow::BreakLoop | Flow::NextRound | Flow::End { success: true, .. } => {
                (RunStatus::Succeeded, None)
            }
            Flow::End { success: false, step } => (
                RunStatus::Failed,
                Some(RunError {
                    step: Some(step),
                    message: RunMessage::new("ended_as_failed"),
                }),
            ),
            Flow::Failed(error) => (RunStatus::Failed, Some(error)),
            // 因为恢复备份取消的写上原因，和手动取消区分（状态一样是已取消）
            Flow::Cancelled if context.for_restore.load(Ordering::SeqCst) => (
                RunStatus::Cancelled,
                Some(RunError {
                    step: None,
                    message: RunMessage::new("cancelled_for_restore"),
                }),
            ),
            Flow::Cancelled => (RunStatus::Cancelled, None),
        };
        context.write(run).await;
        if let (Some(database), Some(keep)) = (&database, settings.keep_runs)
            && let Err(error) = store::trim_runs(database, task_id, keep).await
        {
            tracing::warn!(target: TARGET, task_id, error = %error, "failed to trim runs");
        }
        if is_failure(run.status) && settings.failure_notice != FailureNotice::Off {
            let system = settings.failure_notice == FailureNotice::System;
            self.notice_failure(key, run, system).await;
        }
    }

    /// 这次执行结束了：接着开始排队的下一次。
    async fn start_next(&self, key: &TaskKey) {
        let (task_id, server_id) = (key.task_id.as_str(), key.server_id.as_str());
        let counter = self.run_counter(key);
        let next = {
            let mut runtime = self.runtime.lock().await;
            let restoring = self.is_restoring(server_id);
            runtime.tasks.get_mut(key).and_then(|slot| {
                slot.active = None;
                // 正在恢复备份：排队的不再开始
                if restoring {
                    slot.queue.clear();
                    return None;
                }
                let mut next = slot.queue.pop_front()?;
                let Some(progress) = initial_progress(&slot.entry.actions, &next.id) else {
                    slot.queue.clear();
                    return None;
                };
                next.status = RunStatus::Running;
                next.started_at = record_time();
                // 排队期间可能改过任务名
                next.task_name = slot.entry.name.clone();
                // 排队的自动触发现在才开始：现在才计数（名额排队时已经占了）
                let counted = next.trigger.kind != RunTriggerKind::Manual;
                if counted {
                    slot.started = slot.started.map(|started| started + 1);
                }
                let (active, signal) = Active::new(progress, next.clone());
                slot.active = Some(active);
                Some((next, signal, counted, counter.epoch()))
            })
        };
        self.changed(server_id, task_id);
        // 从队列里拿出来到记下已开始之间，计划时间在数据库里还是「待开始」：这期间软件退出，
        // 重新启动后照样按规则重算，不会丢
        if let Some((next, signal, counted, epoch)) = next {
            let ticket = StartTicket {
                count: counted.then(|| CountTicket { counter: counter.clone(), epoch }),
                done: None,
            };
            self.spawn_run(key.clone(), next, signal, ticket);
        }
    }

    /// 同一任务 1 分钟内只提醒第一次失败。
    async fn notice_failure(&self, key: &TaskKey, run: &AutomationRun, system: bool) {
        let (task_id, server_id) = (key.task_id.as_str(), key.server_id.as_str());
        let now = Utc::now();
        {
            let mut runtime = self.runtime.lock().await;
            let Some(slot) = runtime.tasks.get_mut(key) else {
                return;
            };
            if slot
                .last_failure_notice
                .is_some_and(|at| now - at < FAILURE_NOTICE_INTERVAL)
            {
                return;
            }
            slot.last_failure_notice = Some(now);
        }
        self.notices.send(AutomationNotice::Failed {
            server_id: server_id.to_owned(),
            task_id: task_id.to_owned(),
            task_name: run.task_name.clone(),
            run_id: run.id.clone(),
            error: run.error.clone().unwrap_or(RunError {
                step: None,
                message: RunMessage::new("unknown"),
            }),
            system,
        });
    }
}

/// 开始一次执行时写记录的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StartOutcome {
    /// 记下了，开始执行。
    Started,
    /// 这个计划时间已经被用户从队列里移出：不执行，什么都没写。
    Removed,
    /// 记录写不进数据库：不执行（记成失败）。
    RecordFailed,
    /// 没派出去就结束了（服务器正在恢复备份、任务刚被移走）。
    NotStarted,
}

/// 派出去的一次执行要带的：要不要加次数，和等着结果的触发方。
pub(super) struct StartTicket {
    /// 自动触发要加的次数（手动执行不加）。
    pub(super) count: Option<CountTicket>,
    /// 直接开始的（不是从队列里拿出来的）：触发的一方等写下记录的结果再返回。
    pub(super) done: Option<oneshot::Sender<StartOutcome>>,
}

/// 一次自动触发的执行要加的次数：数据库里的 +1 在这次执行里、开始执行步骤之前，和执行记录
/// 一起加（[`CoreAutomationService::commit_start`]）。
///
/// 这时任务还算正在执行（不能在软件里删除），+1 不会落在删除之后把计数重新建出来；
/// 放在派出去的执行里做，触发的一方中途被取消也不会少加、不会让执行卡住不开始。
pub(super) struct CountTicket {
    pub(super) counter: Arc<RunCounter>,
    /// 开始时的清零代号（见 [`RunCounter`]）。
    pub(super) epoch: u64,
}

/// 一次执行的取消信号，和取消的原因。
pub(super) struct CancelSignal {
    pub(super) receiver: watch::Receiver<bool>,
    /// 是因为恢复备份取消的（见 `restore`）：记录上写明原因。
    pub(super) for_restore: Arc<AtomicBool>,
}

impl Active {
    /// 开始一次执行：内存里的运行状态，和交给执行的取消信号。
    pub(super) fn new(progress: RunningState, run: AutomationRun) -> (Self, CancelSignal) {
        let (cancel, receiver) = watch::channel(false);
        let for_restore = Arc::new(AtomicBool::new(false));
        (
            Self {
                run,
                progress,
                cancel,
                for_restore: for_restore.clone(),
            },
            CancelSignal { receiver, for_restore },
        )
    }
}

/// 一次执行的上下文。
struct Execution<'a, H: AutomationHost> {
    service: &'a CoreAutomationService<H>,
    key: &'a TaskKey,
    task_id: &'a str,
    server_id: &'a str,
    database: Option<InstanceDatabase>,
    cancel: watch::Receiver<bool>,
    /// 是因为恢复备份取消的（见 [`CancelSignal`]）。
    for_restore: Arc<AtomicBool>,
    skipped_any: bool,
    /// 下一步是监听：发命令前订阅好、留给它用的事件（见 `perform` 里的发送命令）。
    early: Option<Subscriptions>,
    /// 正在执行的这一步后面紧跟着监听。
    listen_next: bool,
    recording: Option<Recording>,
    /// 控制台说明行里显示的任务名（写说明的地方大多拿不到 `run`）。
    task_name: String,
    /// 控制台说明行的语言（这次执行开始时的软件语言）。
    language: String,
    /// 现在能用的变量（事件变量、监听匹配到的、循环变量、设置的）。
    scopes: Scopes,
    /// 所在的各层循环（由外到内）的第几轮。
    rounds: Vec<LoopRound>,
    /// 上次把这次执行写进数据库、通知界面的时间；没写过为空。
    last_saved: Option<std::time::Instant>,
    /// 各层步骤列表（由外到内）执行完之后还会不会有步骤执行：为真表示这一层是最后的了
    /// （最外层、或者所在的分支和外层都已经在最后）。决定最后一步能不能取消用。
    tails: Vec<bool>,
    /// 正在执行的这一步之后不会再有步骤执行。
    last_step: bool,
}

/// 连续的快步骤（循环里设置变量等）最多多久写一次：每一步都整条重写的话，
/// 几万步的循环会越跑越慢（记录越来越长，每一步都要重写一遍）。
const SAVE_EVERY: Duration = Duration::from_secs(1);

impl<H: AutomationHost> Execution<'_, H> {
    fn cancelled(&self) -> bool {
        *self.cancel.borrow()
    }

    /// 写库，并把内存里的进度更新成这一次的最新状态。
    /// 记下进度：距上次写入不到 [`SAVE_EVERY`] 时先不写（改动留在 `run` 里，下一次写时一起写）。
    async fn save(&mut self, run: &mut AutomationRun) {
        if self.last_saved.is_some_and(|at| at.elapsed() < SAVE_EVERY) {
            return;
        }
        self.write(run).await;
    }

    /// 马上写进数据库、通知界面（要停下来等的步骤开始前、执行结束时）。
    async fn write(&mut self, run: &mut AutomationRun) {
        self.last_saved = Some(std::time::Instant::now());
        if let Some(database) = &self.database
            && let Err(error) = store::save_run(database, run).await
        {
            tracing::warn!(target: TARGET, task_id = self.task_id, error = %error, "failed to save run");
        }
        self.publish(run).await;
    }

    /// 把内存里的进度更新成这一次的最新状态，通知界面（数据库已经写过）。
    async fn publish(&self, run: &AutomationRun) {
        {
            let mut runtime = self.service.runtime.lock().await;
            if let Some(active) = runtime
                .tasks
                .get_mut(self.key)
                .and_then(|slot| slot.active.as_mut())
                .filter(|active| active.run.id == run.id)
            {
                active.run = run.clone();
            }
        }
        self.service.changed(self.server_id, self.task_id);
    }

    async fn set_progress(&self, step: u32, action: &AutomationAction) {
        let mut runtime = self.service.runtime.lock().await;
        if let Some(active) = runtime
            .tasks
            .get_mut(self.key)
            .and_then(|slot| slot.active.as_mut())
        {
            active.progress.step = step;
            active.progress.action = action.snapshot();
            active.progress.round = self.rounds.last().copied();
            active.progress.cancellable = true;
        }
    }

    /// 进入（`true`）或离开不能中途停的阶段：是最后一步时，这期间不能取消（见 [`RunningState::cancellable`]）。
    async fn uninterruptible(&self, on: bool) {
        let cancellable = !(on && self.last_step);
        let mut runtime = self.service.runtime.lock().await;
        if let Some(active) = runtime
            .tasks
            .get_mut(self.key)
            .and_then(|slot| slot.active.as_mut())
            && active.progress.cancellable != cancellable
        {
            active.progress.cancellable = cancellable;
            drop(runtime);
            self.service.changed(self.server_id, self.task_id);
        }
    }

    /// 按这次执行的语言取文字。
    fn text(&self, key: &str, params: &[(&str, &str)]) -> String {
        sealantern_i18n::t(&self.language, key, params)
    }

    /// 在控制台写一行说明：`[自动任务·任务名] …`，`key` 是说明的文字。
    async fn note(&self, key: &str, params: &[(&str, &str)]) {
        let text = self.text(key, params);
        let line = self.text("automation.note_line", &[("task", &self.task_name), ("text", &text)]);
        self.service.host.console_note(self.server_id, line).await;
    }

    fn subscribe(&self) -> Subscriptions {
        Subscriptions {
            logs: self.service.host.subscribe_logs(),
            lifecycle: self.service.host.subscribe_lifecycle(),
        }
    }

    /// 按顺序执行一组动作，`first` 是第一个动作是第几步（见 [`RunStep::number`]）。
    /// 能用的变量在 `self.scopes` 里，进入分支时加一层、出来时去掉。
    fn run_list<'b>(
        &'b mut self,
        run: &'b mut AutomationRun,
        actions: &'b [AutomationAction],
        first: u32,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Flow> + Send + 'b>>
    where
        H: 'b,
    {
        Box::pin(async move {
            let mut number = first;
            for (index, action) in actions.iter().enumerate() {
                if self.cancelled() {
                    return Flow::Cancelled;
                }
                // 这一步的编号；分支紧跟在它后面编号，下一步要跳过它的分支
                let current = number;
                self.last_step =
                    self.tails.last().copied().unwrap_or(false) && index + 1 == actions.len();
                number += AutomationAction::count(std::slice::from_ref(action));
                self.set_progress(current, action).await;
                run.steps.push(RunStep {
                    number: current,
                    rounds: self.rounds.iter().map(|round| round.current).collect(),
                    action: action.snapshot(),
                    status: StepStatus::Running,
                    at: record_time(),
                    message: None,
                    checks: Vec::new(),
                });
                let step_index = run.steps.len() - 1;
                // 要停下来等的步骤马上写，界面上能看到正在等哪一步；快的步骤合并着写
                if blocks(action) {
                    self.write(run).await;
                } else {
                    self.save(run).await;
                }

                if matches!(action, AutomationAction::Loop { .. }) {
                    let flow = self.run_loop(run, action, step_index, current).await;
                    if !matches!(flow, Flow::Next) {
                        return flow;
                    }
                    continue;
                }
                // 监听只算上一步结束之后的事；上一步是发命令时，命令发出前就订阅好（见 `perform`）
                if !matches!(action, AutomationAction::Listen { .. }) {
                    self.early = None;
                }
                self.listen_next =
                    matches!(actions.get(index + 1), Some(AutomationAction::Listen { .. }));
                let result = match action {
                    // 已经在记录时再遇到「开始记录」、没在记录时遇到「结束记录」，都不做任何事
                    AutomationAction::RecordStart { .. } if self.recording.is_some() => {
                        StepResult::Done(Some(RunMessage::new("record_already_active")))
                    }
                    AutomationAction::RecordStart { .. } => {
                        let logs = self.service.host.subscribe_logs();
                        self.recording = Some(Recording::start(logs, self.server_id.to_owned()));
                        self.note("automation.note_record_start", &[]).await;
                        StepResult::Done(None)
                    }
                    AutomationAction::RecordStop { .. } => match self.recording.take() {
                        Some(recording) => {
                            self.note("automation.note_record_stop", &[]).await;
                            run.recordings.push(recording.finish().await);
                            StepResult::Done(None)
                        }
                        None => StepResult::Done(Some(RunMessage::new("record_not_active"))),
                    },
                    _ => self.perform(action, run).await,
                };
                let step = &mut run.steps[step_index];
                // 要接着执行的分支：哪一组动作、第一步的编号、分支里多出来的变量
                let mut branch: Option<(&'b [AutomationAction], u32, EventVariables)> = None;
                let flow = match result {
                    StepResult::Done(message) => {
                        step.status = StepStatus::Succeeded;
                        step.message = message;
                        Flow::Next
                    }
                    StepResult::Skipped(message) => {
                        step.status = StepStatus::Skipped;
                        step.message = Some(message);
                        self.skipped_any = true;
                        Flow::Next
                    }
                    StepResult::Failed(message) => {
                        step.status = StepStatus::Failed;
                        step.message = Some(message.clone());
                        Flow::Failed(RunError { step: Some(current), message })
                    }
                    StepResult::End(success) => {
                        step.status = StepStatus::Succeeded;
                        Flow::End { success, step: current }
                    }
                    StepResult::Cancelled => {
                        step.status = StepStatus::Skipped;
                        step.message = Some(RunMessage::new("cancelled"));
                        Flow::Cancelled
                    }
                    StepResult::Listened(matched, message) => {
                        step.status = StepStatus::Succeeded;
                        step.message = Some(message);
                        if let AutomationAction::Listen { on_match, on_timeout, .. } = action {
                            // 匹配到的事件变量只在这个分支里可用
                            branch = Some(match matched {
                                Some(found) => (on_match.as_slice(), current + 1, found),
                                None => (
                                    on_timeout.as_slice(),
                                    current + 1 + AutomationAction::count(on_match),
                                    EventVariables::new(),
                                ),
                            });
                        }
                        Flow::Next
                    }
                    StepResult::Decided(outcome) => {
                        step.status = StepStatus::Succeeded;
                        step.message = Some(RunMessage::new(if outcome.met {
                            "condition_met"
                        } else {
                            "condition_unmet"
                        }));
                        step.checks = outcome.checks;
                        if let AutomationAction::If { on_true, on_false, .. } = action {
                            branch = Some(if outcome.met {
                                (on_true.as_slice(), current + 1, EventVariables::new())
                            } else {
                                (
                                    on_false.as_slice(),
                                    current + 1 + AutomationAction::count(on_true),
                                    EventVariables::new(),
                                )
                            });
                        }
                        Flow::Next
                    }
                    StepResult::Break => {
                        step.status = StepStatus::Succeeded;
                        Flow::BreakLoop
                    }
                    StepResult::NextRound => {
                        step.status = StepStatus::Succeeded;
                        Flow::NextRound
                    }
                };
                self.save(run).await;
                if !matches!(flow, Flow::Next) {
                    return flow;
                }
                if let Some((list, first, layer)) = branch {
                    // 分支走完回到这一层：这一步是最后一步，分支里的最后一步才是真的最后
                    let tail = self.last_step;
                    let flow = self.run_branch(run, list, first, layer, tail).await;
                    if !matches!(flow, Flow::Next) {
                        return flow;
                    }
                }
            }
            Flow::Next
        })
    }

    /// 执行一个分支：变量多一层，出来时去掉（分支里新建的变量出来就没了）。
    async fn run_branch(
        &mut self,
        run: &mut AutomationRun,
        actions: &[AutomationAction],
        first: u32,
        layer: EventVariables,
        tail: bool,
    ) -> Flow {
        self.scopes.push(layer);
        self.tails.push(tail);
        let flow = self.run_list(run, actions, first).await;
        self.tails.pop();
        self.scopes.pop();
        flow
    }

    /// 执行一个循环动作（`step_index` 是它在记录里的那一步，结束时写上结果）。
    async fn run_loop(
        &mut self,
        run: &mut AutomationRun,
        action: &AutomationAction,
        step_index: usize,
        current: u32,
    ) -> Flow {
        let AutomationAction::Loop {
            times,
            variable,
            exit,
            body,
            on_exit_unmet,
            ..
        } = action
        else {
            return Flow::Next;
        };
        let times = match expr::loop_times(times, &self.scopes) {
            Ok(times) => times,
            Err(error) => return self.fail_step(run, step_index, current, &error).await,
        };
        let body_first = current + 1;
        let mut checks = Vec::new();
        let mut end = LoopEnd::Finished;
        let mut stopped = None;
        // 循环之后还有没有步骤：循环是最后一步，且最后一轮之后不会走「跑满仍未满足」分支时，
        // 最后一轮循环体里的最后一步才是真的最后
        let loop_last = self.last_step;
        let unmet_may_run = exit.is_some() && !on_exit_unmet.is_empty();
        for round in 1..=times {
            self.rounds.push(LoopRound { current: round, total: times });
            self.scopes
                .push(EventVariables::from([(variable.clone(), round.to_string())]));
            let tail = loop_last && round == times && !unmet_may_run;
            let outcome = self
                .loop_round(run, exit.as_ref(), body, body_first, round, tail)
                .await;
            self.scopes.pop();
            self.rounds.pop();
            match outcome {
                RoundOutcome::Next { checks: round_checks } => {
                    checks = round_checks.unwrap_or(checks);
                }
                RoundOutcome::Ended { end: ended, checks: round_checks } => {
                    checks = round_checks.unwrap_or(checks);
                    end = ended;
                    break;
                }
                RoundOutcome::Stopped(flow) => {
                    stopped = Some((round, flow));
                    break;
                }
                RoundOutcome::Error(error) => {
                    return self.fail_step(run, step_index, current, &error).await;
                }
            }
        }
        // 设了退出条件却跑满了：条件一直没满足。「每轮开始前」只在每轮开始前判断，
        // 最后一轮里才变成满足的也算没满足（要算进去就选「每轮结束后」）
        if exit.is_some() && matches!(end, LoopEnd::Finished) && stopped.is_none() {
            end = LoopEnd::ExitUnmet;
        }

        let step = &mut run.steps[step_index];
        step.checks = checks;
        if let Some((round, flow)) = stopped {
            // 循环里的某一步结束了整次执行（失败、结束任务、取消）
            if matches!(flow, Flow::Cancelled) {
                step.status = StepStatus::Skipped;
                step.message = Some(RunMessage::new("cancelled"));
            } else {
                step.status = StepStatus::Succeeded;
                step.message = Some(RunMessage::new("loop_aborted").with("round", round));
            }
            self.save(run).await;
            return flow;
        }
        step.status = StepStatus::Succeeded;
        step.message = Some(match end {
            LoopEnd::Finished => RunMessage::new("loop_finished").with("rounds", times),
            LoopEnd::ExitMet { round, before: true } => {
                RunMessage::new("loop_exit_before").with("round", round)
            }
            LoopEnd::ExitMet { round, before: false } => {
                RunMessage::new("loop_exit_after").with("round", round)
            }
            LoopEnd::Broken { round } => RunMessage::new("loop_broken").with("round", round),
            LoopEnd::ExitUnmet => RunMessage::new("loop_exit_unmet").with("rounds", times),
        });
        self.save(run).await;
        if matches!(end, LoopEnd::ExitUnmet) {
            let first = body_first + AutomationAction::count(body);
            return self
                .run_branch(run, on_exit_unmet, first, EventVariables::new(), loop_last)
                .await;
        }
        Flow::Next
    }

    /// 循环的一轮：按设置在开始前或结束后判断退出条件，中间执行循环体。
    async fn loop_round(
        &mut self,
        run: &mut AutomationRun,
        exit: Option<&LoopExit>,
        body: &[AutomationAction],
        body_first: u32,
        round: u32,
        tail: bool,
    ) -> RoundOutcome {
        let mut checks = None;
        if let Some(exit) = exit.filter(|exit| exit.check == ExitCheck::BeforeRound) {
            match expr::evaluate(&exit.condition, &self.scopes) {
                Ok(outcome) if outcome.met => {
                    let end = LoopEnd::ExitMet { round, before: true };
                    return RoundOutcome::Ended { end, checks: Some(outcome.checks) };
                }
                Ok(outcome) => checks = Some(outcome.checks),
                Err(error) => return RoundOutcome::Error(error),
            }
        }
        // 每一轮的变量各自一层：这一轮里新建的，下一轮就没了
        match self
            .run_branch(run, body, body_first, EventVariables::new(), tail)
            .await
        {
            // “下一轮”只是跳过这一轮剩下的步骤，下面「每轮结束后」的退出条件照样要判断
            Flow::Next | Flow::NextRound => {}
            Flow::BreakLoop => {
                return RoundOutcome::Ended { end: LoopEnd::Broken { round }, checks };
            }
            flow => return RoundOutcome::Stopped(flow),
        }
        if let Some(exit) = exit.filter(|exit| exit.check == ExitCheck::AfterRound) {
            match expr::evaluate(&exit.condition, &self.scopes) {
                Ok(outcome) if outcome.met => {
                    let end = LoopEnd::ExitMet { round, before: false };
                    return RoundOutcome::Ended { end, checks: Some(outcome.checks) };
                }
                Ok(outcome) => checks = Some(outcome.checks),
                Err(error) => return RoundOutcome::Error(error),
            }
        }
        RoundOutcome::Next { checks }
    }

    /// 把这一步记为失败，整次执行失败。
    async fn fail_step(
        &mut self,
        run: &mut AutomationRun,
        step_index: usize,
        current: u32,
        error: &EvalError,
    ) -> Flow {
        let message = error.message();
        let step = &mut run.steps[step_index];
        step.status = StepStatus::Failed;
        step.message = Some(message.clone());
        self.save(run).await;
        Flow::Failed(RunError { step: Some(current), message })
    }

    /// 等 `duration`，被取消时提前返回 `false`。
    async fn sleep(&mut self, duration: Duration) -> bool {
        tokio::select! {
            _ = tokio::time::sleep(duration) => true,
            _ = until_cancelled(&mut self.cancel) => false,
        }
    }

    async fn running(&self) -> Result<bool, StepResult> {
        self.service
            .host
            .is_running(self.server_id)
            .await
            .map_err(|error| {
                StepResult::Failed(
                    RunMessage::new("server_unavailable").with("detail", error.detail),
                )
            })
    }

    /// 自动任务要开服时先问恢复备份那边（见 `restore`）：有恢复请求在检查备份时等结果。
    /// 可以开服时返回许可，拿到启动调用返回；要恢复了（这次执行会因此取消，记上原因）或者等的
    /// 时候被取消了返回空，调用方按取消处理。`cancellable` 为假时等的期间不理会取消（不能中途
    /// 停的步骤里）。
    async fn start_permit(&mut self, cancellable: bool) -> Option<StartPermit> {
        let (service, server) = (self.service, self.server_id);
        let waited = if cancellable {
            service
                .may_start(server, until_cancelled(&mut self.cancel))
                .await
        } else {
            service.may_start(server, std::future::pending()).await
        };
        match waited {
            Ok(permit) => Some(permit),
            Err(StartBlocked::Restoring) => {
                self.for_restore.store(true, Ordering::SeqCst);
                None
            }
            Err(StartBlocked::Cancelled) => None,
        }
    }

    fn unmet(when_unmet: WhenUnmet, code: &str) -> StepResult {
        match when_unmet {
            WhenUnmet::Skip => StepResult::Skipped(RunMessage::new(code)),
            WhenUnmet::Fail => StepResult::Failed(RunMessage::new(code)),
        }
    }

    async fn perform(&mut self, action: &AutomationAction, run: &AutomationRun) -> StepResult {
        let host = self.service.host.clone();
        let server = self.server_id;
        match action {
            AutomationAction::Command { text, when_unmet, .. } => {
                match self.running().await {
                    Ok(true) => {}
                    Ok(false) => return Self::unmet(*when_unmet, "server_not_running"),
                    Err(result) => return result,
                }
                // 先按行拆开再填变量：变量里就算有换行也变不出多一条命令。
                // 逐行算、逐行发：某一行算不出来时这一步失败，它前面的命令已经发出去了
                for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
                    let line = match expr::render(line, &self.scopes, false) {
                        Ok(line) => line,
                        Err(error) => return StepResult::Failed(error.message()),
                    };
                    let line = line.trim();
                    let command = line.strip_prefix('/').unwrap_or(line);
                    if command.is_empty() {
                        continue;
                    }
                    self.note("automation.note_command", &[("command", command)])
                        .await;
                    // 下一步是监听：在命令写进去之前订阅，回应来得再快也不会漏；
                    // 订阅在写命令的前一刻，之前的输出不算进去
                    if self.listen_next && self.early.is_none() {
                        self.early = Some(self.subscribe());
                    }
                    if let Err(error) = host.send_command(server, command).await {
                        return StepResult::Failed(
                            RunMessage::new("command_failed").with("detail", error.detail),
                        );
                    }
                }
                StepResult::Done(None)
            }
            AutomationAction::Wait { seconds, .. } => {
                self.note("automation.note_wait", &[("seconds", &seconds.to_string())])
                    .await;
                if self.sleep(Duration::from_secs(u64::from(*seconds))).await {
                    StepResult::Done(None)
                } else {
                    StepResult::Cancelled
                }
            }
            AutomationAction::Start {
                wait_ready, timeout_seconds, when_unmet, ..
            } => {
                // 开服先问恢复备份那边（等检查备份的结果，要恢复了就不开）
                let Some(permit) = self.start_permit(true).await else {
                    return StepResult::Cancelled;
                };
                match self.running().await {
                    Ok(false) => {}
                    Ok(true) => return Self::unmet(*when_unmet, "server_already_running"),
                    Err(result) => return result,
                }
                // 先订阅再启动：广播只收订阅之后的消息，启动得快的话 `Done` 会在订阅前错过
                let logs = host.subscribe_logs();
                self.note("automation.note_start", &[]).await;
                let started = host.start(server).await;
                drop(permit);
                if let Err(error) = started {
                    return StepResult::Failed(
                        RunMessage::new("start_failed").with("detail", error.detail),
                    );
                }
                if *wait_ready {
                    // 只认这次启动出来的进程（重启时旧进程关闭前输出的、晚到的都不算）
                    let run = host.current_run(server);
                    self.wait_ready(logs, run, *timeout_seconds).await
                } else {
                    StepResult::Done(None)
                }
            }
            AutomationAction::Stop { force_after_seconds, when_unmet, .. } => {
                match self.running().await {
                    Ok(true) => {}
                    Ok(false) => return Self::unmet(*when_unmet, "server_not_running"),
                    Err(result) => return result,
                }
                let force_after =
                    force_after_seconds.map(|seconds| Duration::from_secs(u64::from(seconds)));
                self.note("automation.note_stop", &[]).await;
                // 等服务器退出时可以取消：取消后不再等，服务器自己继续关闭
                let stopped = tokio::select! {
                    result = host.stop(server, force_after) => result,
                    _ = until_cancelled(&mut self.cancel) => return StepResult::Cancelled,
                };
                match stopped {
                    Ok(()) => StepResult::Done(None),
                    Err(error) => StepResult::Failed(
                        RunMessage::new("stop_failed").with("detail", error.detail),
                    ),
                }
            }
            AutomationAction::Restart { wait_ready, timeout_seconds, .. } => {
                // 重启也要开服：先问恢复备份那边，理由同启动
                let Some(permit) = self.start_permit(true).await else {
                    return StepResult::Cancelled;
                };
                // 先订阅再重启，理由同上
                let logs = host.subscribe_logs();
                self.note("automation.note_restart", &[]).await;
                // 重启本身停不下来；之后等启动完成时可以取消。先标上再看有没有取消，理由同备份
                self.uninterruptible(true).await;
                if self.cancelled() {
                    self.uninterruptible(false).await;
                    return StepResult::Cancelled;
                }
                let restarted = host.restart(server).await;
                drop(permit);
                self.uninterruptible(false).await;
                if let Err(error) = restarted {
                    return StepResult::Failed(
                        RunMessage::new("restart_failed").with("detail", error.detail),
                    );
                }
                if *wait_ready {
                    // 只认这次启动出来的进程（重启时旧进程关闭前输出的、晚到的都不算）
                    let run = host.current_run(server);
                    self.wait_ready(logs, run, *timeout_seconds).await
                } else {
                    StepResult::Done(None)
                }
            }
            AutomationAction::Backup { contents, when_running, .. } => {
                // 同一台服务器的备份一个一个来（见 `backup_lock`）；等的时候可以取消
                let lock = self.service.backup_lock(server);
                let _backing_up = tokio::select! {
                    guard = lock.lock_owned() => guard,
                    _ = until_cancelled(&mut self.cancel) => return StepResult::Cancelled,
                };
                let resume = match self.running().await {
                    Ok(false) => false,
                    Ok(true) => match when_running {
                        BackupWhenRunning::Skip => {
                            return StepResult::Skipped(RunMessage::new("server_running"));
                        }
                        BackupWhenRunning::Fail => {
                            return StepResult::Failed(RunMessage::new("server_running"));
                        }
                        BackupWhenRunning::StopAndResume => {
                            self.note("automation.note_backup_stop_first", &[]).await;
                            // 和“停止服务器”一样可以取消；取消时不备份，也不再启动
                            let stopped = tokio::select! {
                                result = host.stop(server, Some(BACKUP_STOP_FORCE_AFTER)) => result,
                                _ = until_cancelled(&mut self.cancel) => return StepResult::Cancelled,
                            };
                            if let Err(error) = stopped {
                                return StepResult::Failed(
                                    RunMessage::new("stop_failed").with("detail", error.detail),
                                );
                            }
                            true
                        }
                    },
                    Err(result) => return result,
                };
                // 备份一旦开始就不能中途取消（备份服务没有取消），连同之后把服务器启动回来；
                // 开始之前还能取消。先标上再看有没有取消：标上之后的取消请求会被拒绝，不会漏
                self.uninterruptible(true).await;
                if self.cancelled() {
                    self.uninterruptible(false).await;
                    return StepResult::Cancelled;
                }
                let contents_text = backup_contents(&self.language, contents);
                self.note("automation.note_backup", &[("contents", &contents_text)])
                    .await;
                let backup = host.backup(server, contents).await;
                // 备份失败也要把服务器启动回来。这期间有人要恢复这台服务器的备份：等检查备份
                // 的结果，检查通过就不再启动（恢复优先，不然恢复会因为服务器在运行而做不成），
                // 不通过照常启动
                let permit = if resume {
                    Some(self.start_permit(false).await)
                } else {
                    None
                };
                let restoring = matches!(permit, Some(None));
                let resumed = if let Some(Some(_starting)) = &permit {
                    self.note("automation.note_backup_restart", &[]).await;
                    Some(host.start(server).await)
                } else {
                    None
                };
                drop(permit);
                self.uninterruptible(false).await;
                if restoring {
                    return match backup {
                        Ok(name) => StepResult::Done(Some(
                            RunMessage::new("backup_done_not_resumed").with("name", name),
                        )),
                        Err(error) => StepResult::Failed(
                            RunMessage::new("backup_failed").with("detail", error.detail),
                        ),
                    };
                }
                match (backup, resumed) {
                    (Err(error), _) => StepResult::Failed(
                        RunMessage::new("backup_failed").with("detail", error.detail),
                    ),
                    (Ok(_), Some(Err(error))) => StepResult::Failed(
                        RunMessage::new("resume_failed").with("detail", error.detail),
                    ),
                    (Ok(name), Some(Ok(()))) => StepResult::Done(Some(
                        RunMessage::new("backup_done_resumed").with("name", name),
                    )),
                    (Ok(name), None) => {
                        StepResult::Done(Some(RunMessage::new("backup_done").with("name", name)))
                    }
                }
            }
            AutomationAction::Listen { matcher, timeout_seconds, .. } => {
                let subscriptions = self.early.take().unwrap_or_else(|| self.subscribe());
                let event = describe_matcher(&self.language, matcher);
                self.note(
                    "automation.note_listen",
                    &[("event", &event), ("seconds", &timeout_seconds.to_string())],
                )
                .await;
                let result = self.listen(matcher, *timeout_seconds, subscriptions).await;
                match &result {
                    StepResult::Listened(Some(_), _) => {
                        self.note("automation.note_listen_matched", &[]).await;
                    }
                    StepResult::Listened(None, _) => {
                        self.note(
                            "automation.note_listen_timeout",
                            &[("seconds", &timeout_seconds.to_string())],
                        )
                        .await;
                    }
                    _ => {}
                }
                result
            }
            AutomationAction::End { success, .. } => {
                let key = if *success {
                    "automation.note_end_success"
                } else {
                    "automation.note_end_failure"
                };
                self.note(key, &[]).await;
                StepResult::End(*success)
            }
            AutomationAction::Notify { title, message, .. } => {
                // 没有桌面（独立服务端、网页）：没有地方显示，记为跳过
                if !self.service.has_desktop() {
                    return StepResult::Skipped(RunMessage::new("notify_unavailable"));
                }
                // 和发送命令一样填变量：变量里的换行等控制字符会被去掉
                let rendered = expr::render(title.trim(), &self.scopes, false).and_then(|title| {
                    expr::render(message.trim(), &self.scopes, false).map(|body| (title, body))
                });
                let (title, body) = match rendered {
                    Ok(rendered) => rendered,
                    Err(error) => return StepResult::Failed(error.message()),
                };
                self.note("automation.note_notify", &[("title", &title)])
                    .await;
                self.service.notices.send(AutomationNotice::Message {
                    server_id: self.server_id.to_owned(),
                    task_id: self.task_id.to_owned(),
                    task_name: run.task_name.clone(),
                    run_id: run.id.clone(),
                    title,
                    body,
                });
                StepResult::Done(None)
            }
            AutomationAction::If { condition, .. } => {
                match expr::evaluate(condition, &self.scopes) {
                    Ok(outcome) => StepResult::Decided(outcome),
                    Err(error) => StepResult::Failed(error.message()),
                }
            }
            AutomationAction::SetVariable { name, value, .. } => {
                match expr::render(value, &self.scopes, true) {
                    Ok(value) => {
                        let message = RunMessage::new("variable_set")
                            .with("name", name)
                            .with("value", &value);
                        self.scopes.set(name, value);
                        StepResult::Done(Some(message))
                    }
                    Err(error) => StepResult::Failed(error.message()),
                }
            }
            AutomationAction::Break { .. } => StepResult::Break,
            AutomationAction::Continue { .. } => StepResult::NextRound,
            // 在 run_list 里处理
            AutomationAction::RecordStart { .. }
            | AutomationAction::RecordStop { .. }
            | AutomationAction::Loop { .. } => StepResult::Done(None),
        }
    }

    /// 等一个事件，最多等 `timeout_seconds` 秒。
    async fn listen(
        &mut self,
        matcher: &EventMatcher,
        timeout_seconds: u32,
        mut subscriptions: Subscriptions,
    ) -> StepResult {
        let Some(compiled) = CompiledMatcher::new(matcher) else {
            return StepResult::Failed(RunMessage::new("pattern_invalid"));
        };
        // 「服务器启动 / 停止 / 启动完成」是状态：开始监听时已经是这个状态就直接算满足
        // （比如「停止服务器」后面监听「服务器停止」）。先订阅好再看，看完到订阅之间不会漏
        if let Some(variables) = self.already(&compiled).await {
            return StepResult::Listened(Some(variables), RunMessage::new("listen_already"));
        }
        let started = Instant::now();
        let deadline = tokio::time::sleep(Duration::from_secs(u64::from(timeout_seconds)));
        tokio::pin!(deadline);
        let state_event = compiled.is_state_event();
        let ready_event = compiled.event() == AutomationEventKind::ServerReady;
        let (format, bungee) = self.service.ready_rules(self.server_id).await;
        // 广播关闭（软件正在退出）后只等超时或取消
        let mut open = true;
        loop {
            let found = tokio::select! {
                _ = &mut deadline => {
                    return StepResult::Listened(
                        None,
                        RunMessage::new("listen_timeout").with("seconds", timeout_seconds),
                    );
                }
                _ = until_cancelled(&mut self.cancel) => return StepResult::Cancelled,
                event = subscriptions.logs.recv(), if open && !state_event => match event {
                    Ok(event) if event.instance_id == self.server_id && event.line.source == "server" => {
                        if ready_event {
                            // 和「等待启动完成」、启动完成事件同一个判断；只认现在这个进程的
                            // （重启时旧进程晚到的输出不算，监听期间又重启了的认新的）
                            (self.service.host.current_run(self.server_id) == Some(event.run))
                                .then(|| events::ready_line(&event.line.line, format.as_deref(), bungee))
                                .flatten()
                        } else {
                            compiled.match_line(&ParsedLine::new(&event.line.line, format.as_deref()))
                        }
                    }
                    Ok(_) => None,
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(target: TARGET, server_id = self.server_id, skipped, "listen step missed log lines");
                        None
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        open = false;
                        None
                    }
                },
                event = subscriptions.lifecycle.recv(), if open && state_event => match event {
                    Ok(event) if event.instance_id == self.server_id => {
                        let (kind, variables) = lifecycle_event(&event.kind);
                        compiled.match_state(kind, &variables)
                    }
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => None,
                    Err(broadcast::error::RecvError::Closed) => {
                        open = false;
                        None
                    }
                },
            };
            if let Some(variables) = found {
                return StepResult::Listened(
                    Some(variables),
                    RunMessage::new("listen_matched").with("seconds", started.elapsed().as_secs()),
                );
            }
        }
    }

    /// 状态类的监听：开始监听时服务器已经是这个状态，返回变量（启动完成带这次启动的用时）。
    async fn already(&self, compiled: &CompiledMatcher) -> Option<EventVariables> {
        let event = compiled.event();
        match event {
            AutomationEventKind::ServerStarted | AutomationEventKind::ServerStopped => {
                let running = self.service.host.is_running(self.server_id).await.ok()?;
                (running == (event == AutomationEventKind::ServerStarted))
                    .then(|| compiled.match_state(event, &EventVariables::new()))
                    .flatten()
            }
            AutomationEventKind::ServerReady => self
                .service
                .ready_state(self.server_id)
                .map(|seconds| EventVariables::from([("seconds".to_owned(), seconds)])),
            _ => None,
        }
    }

    /// 等第 `run` 次启动的进程在控制台输出启动完成（`Done (…)!`），进程退出或超时都算失败。
    /// `run` 为空（进程已经没了）时只会等到进程检查发现它退出。日志是启动前就订阅的，
    /// 启动得再快也不会漏这次的；之前的进程的输出不算。
    async fn wait_ready(
        &mut self,
        mut logs: broadcast::Receiver<LogEvent>,
        run: Option<u64>,
        timeout_seconds: u32,
    ) -> StepResult {
        let started = Instant::now();
        let deadline = tokio::time::sleep(Duration::from_secs(u64::from(timeout_seconds)));
        tokio::pin!(deadline);
        let mut process_check = tokio::time::interval(READY_PROCESS_CHECK);
        process_check.tick().await;
        let (format, bungee) = self.service.ready_rules(self.server_id).await;
        // 广播关闭（软件正在退出）后只等超时或取消，和监听一样
        let mut open = true;
        loop {
            tokio::select! {
                _ = &mut deadline => {
                    return StepResult::Failed(RunMessage::new("ready_timeout").with("seconds", timeout_seconds));
                }
                _ = until_cancelled(&mut self.cancel) => return StepResult::Cancelled,
                _ = process_check.tick() => {
                    // 进程退出了，或者换成了别的进程（等的期间被停掉又启动了）：等的那个进程
                    // 不会再启动完成了
                    if let Ok(false) = self.service.host.is_running(self.server_id).await {
                        return StepResult::Failed(RunMessage::new("server_exited"));
                    }
                    if self.service.host.current_run(self.server_id) != run {
                        return StepResult::Failed(RunMessage::new("server_exited"));
                    }
                }
                // 和「启动完成」事件同一个判断（`event::ready_line`）：套得上格式前缀按正文，
                // 套不上（格式认错、改过 log4j 前缀）就整行找，所以格式认错时也等得到
                event = logs.recv(), if open => match event {
                    Ok(event) if event.instance_id == self.server_id
                        && event.line.source == "server"
                        && Some(event.run) == run
                        && events::ready_line(&event.line.line, format.as_deref(), bungee).is_some() => {
                        // 晚到的：这一行处理到时进程已经换了，后面的命令会发给新的进程
                        if self.service.host.current_run(self.server_id) != run {
                            return StepResult::Failed(RunMessage::new("server_exited"));
                        }
                        return StepResult::Done(Some(
                            RunMessage::new("ready_in").with("seconds", started.elapsed().as_secs()),
                        ));
                    }
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(target: TARGET, server_id = self.server_id, skipped, "missed log lines while waiting for startup");
                    }
                    Err(broadcast::error::RecvError::Closed) => open = false,
                },
            }
        }
    }
}

/// 等到这一次被取消。发送端没了（不会再取消）时一直等。
async fn until_cancelled(cancel: &mut watch::Receiver<bool>) {
    if cancel.wait_for(|cancelled| *cancelled).await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// 控制台说明里的事件描述，事件名和编辑页的一致。
fn describe_matcher(language: &str, matcher: &EventMatcher) -> String {
    let t = |key: &str, params: &[(&str, &str)]| sealantern_i18n::t(language, key, params);
    let list = t("common.list_separator", &[]);
    if matcher.event == AutomationEventKind::Custom {
        let parts: Vec<String> = [
            ("automation.matcher_prefix", &matcher.prefix_pattern),
            ("automation.matcher_body", &matcher.body_pattern),
        ]
        .into_iter()
        .filter(|(_, pattern)| !pattern.trim().is_empty())
        .map(|(key, pattern)| t(key, &[("pattern", pattern.trim())]))
        .collect();
        return t("automation.matcher_custom", &[("parts", &parts.join(&list))]);
    }
    let event = serde_json::to_value(matcher.event)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default();
    let label = t(&format!("automation.event_{event}"), &[]);
    let mut filters = Vec::new();
    if !matcher.players.is_empty() {
        filters.push(matcher.players.join(&list));
    }
    if matcher.event == AutomationEventKind::PlayerChat && !matcher.keyword.trim().is_empty() {
        filters.push(t("automation.matcher_keyword", &[("keyword", matcher.keyword.trim())]));
    }
    if filters.is_empty() {
        label
    } else {
        let filters = filters.join(&t("common.clause_separator", &[]));
        t("automation.matcher_filtered", &[("event", &label), ("filters", &filters)])
    }
}

/// 控制台说明里的备份内容。
fn backup_contents(language: &str, contents: &[BackupContentType]) -> String {
    contents
        .iter()
        .map(|content| {
            let name = match content {
                BackupContentType::World => "world",
                BackupContentType::Config => "config",
                BackupContentType::Plugins => "plugins",
                BackupContentType::Core => "core",
                BackupContentType::Logs => "logs",
            };
            sealantern_i18n::t(language, &format!("automation.backup_{name}"), &[])
        })
        .collect::<Vec<_>>()
        .join(&sealantern_i18n::t(language, "common.list_separator", &[]))
}
