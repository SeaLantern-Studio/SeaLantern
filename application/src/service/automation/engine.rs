//! 触发规则和动作执行。

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, SubsecRound, Utc};
use sealantern_contract::AutomationServiceError;
use sealantern_contract::automation::{
    AutomationAction, AutomationEventKind, AutomationMessage, AutomationNotice, AutomationRun,
    BackupWhenRunning, EventMatcher, FailureNotice, ListenBranch, RunError, RunMessage, RunStatus,
    RunStep, RunTrigger, RunTriggerKind, RunningState, SkipNotice, SkipReason, SkippedTrigger,
    StepPathPart, StepStatus, WhenRunning, WhenUnmet,
};
use sealantern_contract::backup::BackupContentType;
use sealantern_feature::server::InstanceDatabase;
use sealantern_feature::server::automation::event::{
    self as events, CompiledMatcher, EventVariables, ParsedLine,
};
use sealantern_feature::server::automation::store;
use tokio::sync::{broadcast, oneshot, watch};

use crate::service::{LogEvent, ServerLifecycleEvent, ServerLifecycleKind};

use super::{
    Active, AutomationHost, CoreAutomationService, FAILURE_NOTICE_INTERVAL, TARGET, is_failure,
    storage_error,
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
                "exit_code".to_owned(),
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
    }
}

/// 补跑错过的时间点 `at`。
pub(super) fn catch_up_trigger(at: DateTime<Utc>) -> RunTrigger {
    RunTrigger {
        scheduled_at: Some(at),
        ..schedule_trigger()
    }
}

pub(super) fn manual_trigger() -> RunTrigger {
    RunTrigger {
        kind: RunTriggerKind::Manual,
        event: None,
        variables: BTreeMap::new(),
        scheduled_at: None,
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
    /// 手动执行：不受次数保护，正在执行时总是排队，不计入总执行次数。
    Manual,
}

enum Decision {
    Start(watch::Receiver<bool>),
    Queue,
    Skip(SkipReason, Option<u32>),
    Ignore,
}

/// 一次执行刚开始时的进度；任务没有动作时为空（外部改坏的 sl.json）。
fn initial_progress(actions: &[AutomationAction], queued: usize) -> Option<RunningState> {
    actions.first().map(|action| RunningState {
        step: 1,
        total: actions.len() as u32,
        action: action.snapshot(),
        queued: queued as u32,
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
    }
}

/// 一段动作执行完之后怎么继续。
enum Flow {
    Continue,
    /// “结束”动作：立即结束，记为成功或失败。
    End {
        success: bool,
        path: Vec<StepPathPart>,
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
    pub(super) async fn trigger(
        &self,
        task_id: &str,
        trigger: RunTrigger,
        mode: TriggerMode,
    ) -> Result<Accepted, AutomationServiceError> {
        let manual = mode == TriggerMode::Manual;
        let auto = mode == TriggerMode::Auto;
        let now = record_time();
        let (decision, server_id, dir, run, max_runs) = {
            let mut runtime = self.runtime.lock().await;
            let slot = runtime
                .tasks
                .get_mut(task_id)
                .ok_or(AutomationServiceError::TaskNotFound)?;
            let settings = slot.entry.settings.clone();
            let decision = if (!manual && !slot.entry.enabled) || slot.entry.actions.is_empty() {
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
                    if !auto {
                        Decision::Queue
                    } else {
                        match settings.when_running {
                            WhenRunning::Skip => Decision::Skip(SkipReason::Running, None),
                            WhenRunning::Queue
                                if slot.queue.len() as u32 >= settings.queue_limit =>
                            {
                                Decision::Skip(SkipReason::QueueFull, Some(settings.queue_limit))
                            }
                            WhenRunning::Queue => Decision::Queue,
                        }
                    }
                } else if let Some(progress) = initial_progress(&slot.entry.actions, 0) {
                    let (cancel, receiver) = watch::channel(false);
                    let run = new_run(task_id, &slot.entry.name, trigger.clone(), now, false);
                    slot.active = Some(Active { progress, run, cancel });
                    Decision::Start(receiver)
                } else {
                    Decision::Ignore
                }
            };
            let run = match &decision {
                Decision::Start(_) => slot.active.as_ref().map(|active| active.run.clone()),
                Decision::Queue => {
                    let run = new_run(task_id, &slot.entry.name, trigger.clone(), now, true);
                    slot.queue.push_back(run.clone());
                    if let Some(active) = &mut slot.active {
                        active.progress.queued = slot.queue.len() as u32;
                    }
                    Some(run)
                }
                _ => None,
            };
            if auto && matches!(decision, Decision::Start(_) | Decision::Queue) {
                slot.recent.push_back(now);
            }
            (decision, slot.server_id.clone(), slot.dir.clone(), run, settings.max_runs)
        };

        let accepted = match decision {
            Decision::Ignore => return Ok(Accepted::Ignored),
            Decision::Skip(reason, limit) => {
                self.record_skip(task_id, &server_id, &dir, trigger, reason, limit, now)
                    .await?;
                self.changed(&server_id, task_id);
                return Ok(Accepted::Skipped);
            }
            Decision::Start(cancel) => {
                if let Some(run) = run {
                    self.spawn_run(task_id.to_owned(), run, cancel);
                }
                Accepted::Started
            }
            Decision::Queue => Accepted::Queued,
        };

        if !manual {
            let database = self.database(&dir).await?;
            let count = store::increment_run_count(&database, task_id)
                .await
                .map_err(storage_error)?;
            if max_runs.is_some_and(|max| count >= max) {
                self.auto_disable(task_id, &dir).await;
            }
        }
        self.changed(&server_id, task_id);
        Ok(accepted)
    }

    /// 总执行次数用完后自动停用。这一次照常执行，排队的也不移出。
    async fn auto_disable(&self, task_id: &str, dir: &std::path::Path) {
        let id = task_id.to_owned();
        let result = self
            .write_entry(dir, move |entries| match entries.iter_mut().find(|item| item.id == id) {
                Some(item) => {
                    item.enabled = false;
                    true
                }
                None => false,
            })
            .await;
        if let Err(error) = result {
            tracing::warn!(target: TARGET, task_id, error = %error, "failed to disable task after max runs");
            return;
        }
        let mut runtime = self.runtime.lock().await;
        if let Some(slot) = runtime.tasks.get_mut(task_id) {
            slot.entry.enabled = false;
            slot.next_due = None;
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn record_skip(
        &self,
        task_id: &str,
        server_id: &str,
        dir: &std::path::Path,
        trigger: RunTrigger,
        reason: SkipReason,
        limit: Option<u32>,
        now: DateTime<Utc>,
    ) -> Result<(), AutomationServiceError> {
        let (task_name, system) = {
            let runtime = self.runtime.lock().await;
            runtime
                .tasks
                .get(task_id)
                .map(|slot| {
                    (slot.entry.name.clone(), slot.entry.settings.skip_notice == SkipNotice::System)
                })
                .unwrap_or_default()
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
            let _ = self.notices.send(AutomationNotice::Skipped {
                server_id: server_id.to_owned(),
                task_id: task_id.to_owned(),
                task_name,
                skip,
                system,
            });
        }
        Ok(())
    }

    fn spawn_run(&self, task_id: String, run: AutomationRun, cancel: watch::Receiver<bool>) {
        let Some(service) = self.me.upgrade() else {
            return;
        };
        tokio::spawn(async move { service.execute(task_id, run, cancel).await });
    }

    /// 执行一次，结束后接着开始队列里的下一次。
    async fn execute(
        self: Arc<Self>,
        task_id: String,
        mut run: AutomationRun,
        cancel: watch::Receiver<bool>,
    ) {
        let Some((server_id, dir, actions, settings)) = ({
            let runtime = self.runtime.lock().await;
            runtime.tasks.get(&task_id).map(|slot| {
                (
                    slot.server_id.clone(),
                    slot.dir.clone(),
                    slot.entry.actions.clone(),
                    slot.entry.settings.clone(),
                )
            })
        }) else {
            return;
        };

        let database = match self.database(&dir).await {
            Ok(database) => Some(database),
            Err(error) => {
                tracing::error!(target: TARGET, task_id, error = %error, "run will not be recorded");
                None
            }
        };
        let mut context = Execution {
            service: &self,
            task_id: &task_id,
            server_id: &server_id,
            database: database.clone(),
            cancel,
            skipped_any: false,
            total: actions.len() as u32,
            early: None,
            recording: None,
            task_name: run.task_name.clone(),
            run_id: run.id.clone(),
            run_started_at: run.started_at,
        };
        context.save(&mut run).await;
        let variables = run.trigger.variables.clone();
        let flow = context.run_list(&mut run, &actions, &[], &variables).await;
        // 没有「结束记录」的记录在任务结束时结束
        if let Some(recording) = context.recording.take() {
            run.recordings.push(recording.finish().await);
        }

        let now = record_time();
        run.finished_at = Some(now);
        (run.status, run.error) = match flow {
            Flow::Continue | Flow::End { success: true, .. } if context.skipped_any => {
                (RunStatus::SucceededWithSkips, None)
            }
            Flow::Continue | Flow::End { success: true, .. } => (RunStatus::Succeeded, None),
            Flow::End { success: false, path } => (
                RunStatus::Failed,
                Some(RunError {
                    step: Some(path),
                    message: RunMessage::new("ended_as_failed"),
                }),
            ),
            Flow::Failed(error) => (RunStatus::Failed, Some(error)),
            Flow::Cancelled => (RunStatus::Cancelled, None),
        };
        context.save(&mut run).await;
        if let (Some(database), Some(keep)) = (&database, settings.keep_runs)
            && let Err(error) = store::trim_runs(database, &task_id, keep).await
        {
            tracing::warn!(target: TARGET, task_id, error = %error, "failed to trim runs");
        }
        if is_failure(run.status) && settings.failure_notice != FailureNotice::Off {
            let system = settings.failure_notice == FailureNotice::System;
            self.notice_failure(&task_id, &server_id, &run, system)
                .await;
        }

        // 接着开始排队的下一次
        let next = {
            let mut runtime = self.runtime.lock().await;
            runtime.tasks.get_mut(&task_id).and_then(|slot| {
                slot.active = None;
                let mut next = slot.queue.pop_front()?;
                let Some(progress) = initial_progress(&slot.entry.actions, slot.queue.len()) else {
                    slot.queue.clear();
                    return None;
                };
                next.status = RunStatus::Running;
                next.started_at = record_time();
                let (cancel, receiver) = watch::channel(false);
                slot.active = Some(Active { progress, run: next.clone(), cancel });
                Some((next, receiver))
            })
        };
        self.changed(&server_id, &task_id);
        if let Some((next, receiver)) = next {
            self.spawn_run(task_id, next, receiver);
        }
    }

    /// 同一任务 1 分钟内只提醒第一次失败。
    async fn notice_failure(
        &self,
        task_id: &str,
        server_id: &str,
        run: &AutomationRun,
        system: bool,
    ) {
        let now = Utc::now();
        {
            let mut runtime = self.runtime.lock().await;
            let Some(slot) = runtime.tasks.get_mut(task_id) else {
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
        let _ = self.notices.send(AutomationNotice::Failed {
            server_id: server_id.to_owned(),
            task_id: task_id.to_owned(),
            task_name: run.task_name.clone(),
            run_id: run.id.clone(),
            run_started_at: run.started_at,
            error: run.error.clone().unwrap_or(RunError {
                step: None,
                message: RunMessage::new("unknown"),
            }),
            system,
        });
    }
}

/// 一次执行的上下文。
struct Execution<'a, H: AutomationHost> {
    service: &'a CoreAutomationService<H>,
    task_id: &'a str,
    server_id: &'a str,
    database: Option<InstanceDatabase>,
    cancel: watch::Receiver<bool>,
    skipped_any: bool,
    total: u32,
    /// 提前订阅好、留给下一个监听用的事件。
    early: Option<Subscriptions>,
    recording: Option<Recording>,
    /// 控制台说明行里显示的任务名。
    task_name: String,
    /// 这次执行的编号和开始时间，桌面通知点开时用来打开这次执行。
    run_id: String,
    run_started_at: DateTime<Utc>,
}

impl<H: AutomationHost> Execution<'_, H> {
    fn cancelled(&self) -> bool {
        *self.cancel.borrow()
    }

    /// 写库，并把内存里的进度更新成这一次的最新状态。
    async fn save(&self, run: &mut AutomationRun) {
        {
            let mut runtime = self.service.runtime.lock().await;
            if let Some(active) = runtime
                .tasks
                .get_mut(self.task_id)
                .and_then(|slot| slot.active.as_mut())
                .filter(|active| active.run.id == run.id)
            {
                active.run = run.clone();
            }
        }
        if let Some(database) = &self.database
            && let Err(error) = store::save_run(database, run).await
        {
            tracing::warn!(target: TARGET, task_id = self.task_id, error = %error, "failed to save run");
        }
        self.service.changed(self.server_id, self.task_id);
    }

    async fn set_progress(&self, path: &[StepPathPart], action: &AutomationAction) {
        let Some(StepPathPart::Index(step)) = path.first().copied() else {
            return;
        };
        let mut runtime = self.service.runtime.lock().await;
        if let Some(active) = runtime
            .tasks
            .get_mut(self.task_id)
            .and_then(|slot| slot.active.as_mut())
        {
            active.progress.step = step;
            active.progress.total = self.total;
            active.progress.action = action.snapshot();
        }
    }

    /// 在控制台写一行说明：`[自动任务·任务名] …`。
    async fn note(&self, text: impl std::fmt::Display) {
        self.service
            .host
            .console_note(self.server_id, format!("[自动任务·{}] {text}", self.task_name))
            .await;
    }

    fn subscribe(&self) -> Subscriptions {
        Subscriptions {
            logs: self.service.host.subscribe_logs(),
            lifecycle: self.service.host.subscribe_lifecycle(),
        }
    }

    /// 按顺序执行一组动作，`prefix` 是这组动作所在的路径，`variables` 是这里能用的变量。
    fn run_list<'b>(
        &'b mut self,
        run: &'b mut AutomationRun,
        actions: &'b [AutomationAction],
        prefix: &'b [StepPathPart],
        variables: &'b EventVariables,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Flow> + Send + 'b>>
    where
        H: 'b,
    {
        Box::pin(async move {
            for (index, action) in actions.iter().enumerate() {
                if self.cancelled() {
                    return Flow::Cancelled;
                }
                let mut path = prefix.to_vec();
                path.push(StepPathPart::Index(index as u32 + 1));
                self.set_progress(&path, action).await;
                run.steps.push(RunStep {
                    path: path.clone(),
                    action: action.snapshot(),
                    status: StepStatus::Running,
                    at: record_time(),
                    message: None,
                });
                let step_index = run.steps.len() - 1;
                self.save(run).await;

                if matches!(action, AutomationAction::Command { .. })
                    && matches!(actions.get(index + 1), Some(AutomationAction::Listen { .. }))
                {
                    self.early = Some(self.subscribe());
                }
                let result = match action {
                    // 已经在记录时再遇到「开始记录」、没在记录时遇到「结束记录」，都不做任何事
                    AutomationAction::RecordStart { .. } if self.recording.is_some() => {
                        StepResult::Done(Some(RunMessage::new("record_already_active")))
                    }
                    AutomationAction::RecordStart { .. } => {
                        let logs = self.service.host.subscribe_logs();
                        self.recording = Some(Recording::start(logs, self.server_id.to_owned()));
                        self.note("开始记录").await;
                        StepResult::Done(None)
                    }
                    AutomationAction::RecordStop { .. } => match self.recording.take() {
                        Some(recording) => {
                            self.note("结束记录").await;
                            run.recordings.push(recording.finish().await);
                            StepResult::Done(None)
                        }
                        None => StepResult::Done(Some(RunMessage::new("record_not_active"))),
                    },
                    _ => self.perform(action, variables).await,
                };
                let step = &mut run.steps[step_index];
                let mut branch = None;
                let flow = match result {
                    StepResult::Done(message) => {
                        step.status = StepStatus::Succeeded;
                        step.message = message;
                        Flow::Continue
                    }
                    StepResult::Skipped(message) => {
                        step.status = StepStatus::Skipped;
                        step.message = Some(message);
                        self.skipped_any = true;
                        Flow::Continue
                    }
                    StepResult::Failed(message) => {
                        step.status = StepStatus::Failed;
                        step.message = Some(message.clone());
                        Flow::Failed(RunError { step: Some(path.clone()), message })
                    }
                    StepResult::End(success) => {
                        step.status = StepStatus::Succeeded;
                        Flow::End { success, path: path.clone() }
                    }
                    StepResult::Cancelled => {
                        step.status = StepStatus::Skipped;
                        step.message = Some(RunMessage::new("cancelled"));
                        Flow::Cancelled
                    }
                    StepResult::Listened(matched, message) => {
                        step.status = StepStatus::Succeeded;
                        step.message = Some(message);
                        branch = Some(matched);
                        Flow::Continue
                    }
                };
                self.save(run).await;
                if !matches!(flow, Flow::Continue) {
                    return flow;
                }
                if let (Some(matched), AutomationAction::Listen { on_match, on_timeout, .. }) =
                    (branch, action)
                {
                    let mut branch_path = path;
                    let flow = match matched {
                        Some(found) => {
                            branch_path.push(StepPathPart::Branch(ListenBranch::OnMatch));
                            // 匹配到的事件变量只在这个分支里可用
                            let mut scoped = variables.clone();
                            scoped.extend(found);
                            self.run_list(run, on_match, &branch_path, &scoped).await
                        }
                        None => {
                            branch_path.push(StepPathPart::Branch(ListenBranch::OnTimeout));
                            self.run_list(run, on_timeout, &branch_path, variables)
                                .await
                        }
                    };
                    if !matches!(flow, Flow::Continue) {
                        return flow;
                    }
                }
            }
            Flow::Continue
        })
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

    fn unmet(when_unmet: WhenUnmet, code: &str) -> StepResult {
        match when_unmet {
            WhenUnmet::Skip => StepResult::Skipped(RunMessage::new(code)),
            WhenUnmet::Fail => StepResult::Failed(RunMessage::new(code)),
        }
    }

    async fn perform(
        &mut self,
        action: &AutomationAction,
        variables: &EventVariables,
    ) -> StepResult {
        let host = self.service.host.clone();
        let server = self.server_id;
        match action {
            AutomationAction::Command { text, when_unmet, .. } => {
                match self.running().await {
                    Ok(true) => {}
                    Ok(false) => return Self::unmet(*when_unmet, "server_not_running"),
                    Err(result) => return result,
                }
                // 先按行拆开再填变量：变量里就算有换行也变不出多一条命令
                for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
                    let line = events::substitute(line, variables);
                    let line = line.trim();
                    let command = line.strip_prefix('/').unwrap_or(line);
                    if command.is_empty() {
                        continue;
                    }
                    self.note(format!("发送命令：{command}")).await;
                    if let Err(error) = host.send_command(server, command).await {
                        return StepResult::Failed(
                            RunMessage::new("command_failed").with("detail", error.detail),
                        );
                    }
                }
                StepResult::Done(None)
            }
            AutomationAction::Wait { seconds, .. } => {
                self.note(format!("等待 {seconds} 秒")).await;
                if self.sleep(Duration::from_secs(u64::from(*seconds))).await {
                    StepResult::Done(None)
                } else {
                    StepResult::Cancelled
                }
            }
            AutomationAction::Start {
                wait_ready, timeout_seconds, when_unmet, ..
            } => {
                match self.running().await {
                    Ok(false) => {}
                    Ok(true) => return Self::unmet(*when_unmet, "server_already_running"),
                    Err(result) => return result,
                }
                let logs = host.subscribe_logs();
                self.note("启动服务器").await;
                if let Err(error) = host.start(server).await {
                    return StepResult::Failed(
                        RunMessage::new("start_failed").with("detail", error.detail),
                    );
                }
                if *wait_ready {
                    self.wait_ready(logs, *timeout_seconds).await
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
                self.note("停止服务器").await;
                match host.stop(server, force_after).await {
                    Ok(()) => StepResult::Done(None),
                    Err(error) => StepResult::Failed(
                        RunMessage::new("stop_failed").with("detail", error.detail),
                    ),
                }
            }
            AutomationAction::Restart { wait_ready, timeout_seconds, .. } => {
                let logs = host.subscribe_logs();
                self.note("重启服务器").await;
                if let Err(error) = host.restart(server).await {
                    return StepResult::Failed(
                        RunMessage::new("restart_failed").with("detail", error.detail),
                    );
                }
                if *wait_ready {
                    self.wait_ready(logs, *timeout_seconds).await
                } else {
                    StepResult::Done(None)
                }
            }
            AutomationAction::Backup { contents, when_running, .. } => {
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
                            self.note("备份前先停止服务器").await;
                            if let Err(error) =
                                host.stop(server, Some(BACKUP_STOP_FORCE_AFTER)).await
                            {
                                return StepResult::Failed(
                                    RunMessage::new("stop_failed").with("detail", error.detail),
                                );
                            }
                            true
                        }
                    },
                    Err(result) => return result,
                };
                self.note(format!("备份：{}", backup_contents(contents)))
                    .await;
                let backup = host.backup(server, contents).await;
                // 备份失败也要把服务器启动回来
                let resumed = if resume {
                    self.note("备份结束，重新启动服务器").await;
                    Some(host.start(server).await)
                } else {
                    None
                };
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
                self.note(format!(
                    "监听「{}」，最多 {timeout_seconds} 秒",
                    describe_matcher(matcher)
                ))
                .await;
                let result = self.listen(matcher, *timeout_seconds, subscriptions).await;
                match &result {
                    StepResult::Listened(Some(_), _) => self.note("监听结束：已等到").await,
                    StepResult::Listened(None, _) => {
                        self.note(format!("监听结束：{timeout_seconds} 秒内没有等到"))
                            .await;
                    }
                    _ => {}
                }
                result
            }
            AutomationAction::End { success, .. } => {
                let outcome = if *success { "成功" } else { "失败" };
                self.note(format!("结束任务，记为{outcome}")).await;
                StepResult::End(*success)
            }
            AutomationAction::Notify { title, message, .. } => {
                let Some(notifier) = self.service.notifier.get() else {
                    self.note("桌面通知：没有桌面环境，跳过").await;
                    return StepResult::Skipped(RunMessage::new("no_desktop"));
                };
                // 和发送命令一样填变量：变量里的换行等控制字符会被去掉
                let title = events::substitute(title.trim(), variables);
                let body = events::substitute(message.trim(), variables);
                self.note(format!("桌面通知：{title}")).await;
                notifier.notify(AutomationMessage {
                    server_id: self.server_id.to_owned(),
                    task_id: self.task_id.to_owned(),
                    task_name: self.task_name.clone(),
                    run_id: self.run_id.clone(),
                    run_started_at: self.run_started_at,
                    title,
                    body,
                });
                StepResult::Done(None)
            }
            // 在 run_list 里处理
            AutomationAction::RecordStart { .. } | AutomationAction::RecordStop { .. } => {
                StepResult::Done(None)
            }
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
        let started = Instant::now();
        let deadline = tokio::time::sleep(Duration::from_secs(u64::from(timeout_seconds)));
        tokio::pin!(deadline);
        let state_event = compiled.is_state_event();
        let format = self.service.current_log_format(self.server_id).await;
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
                        compiled.match_line(&ParsedLine::new(&event.line.line, format.as_deref()))
                    }
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => None,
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

    /// 等控制台出现启动完成（`Done (…)!`），进程退出或超时都算失败。
    async fn wait_ready(
        &mut self,
        mut logs: broadcast::Receiver<LogEvent>,
        timeout_seconds: u32,
    ) -> StepResult {
        let started = Instant::now();
        let format = self.service.current_log_format(self.server_id).await;
        let deadline = tokio::time::sleep(Duration::from_secs(u64::from(timeout_seconds)));
        tokio::pin!(deadline);
        let mut process_check = tokio::time::interval(READY_PROCESS_CHECK);
        process_check.tick().await;
        loop {
            tokio::select! {
                _ = &mut deadline => {
                    return StepResult::Failed(RunMessage::new("ready_timeout").with("seconds", timeout_seconds));
                }
                _ = until_cancelled(&mut self.cancel) => return StepResult::Cancelled,
                _ = process_check.tick() => {
                    if let Ok(false) = self.service.host.is_running(self.server_id).await {
                        return StepResult::Failed(RunMessage::new("server_exited"));
                    }
                }
                event = logs.recv() => match event {
                    Ok(event) if event.instance_id == self.server_id
                        && event.line.source == "server"
                        && events::is_ready_line(&event.line.line, format.as_deref()) => {
                        return StepResult::Done(Some(
                            RunMessage::new("ready_in").with("seconds", started.elapsed().as_secs()),
                        ));
                    }
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => {
                        return StepResult::Failed(RunMessage::new("server_exited"));
                    }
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

/// 控制台说明里的事件描述，和编辑页的中文名称一致。
fn describe_matcher(matcher: &EventMatcher) -> String {
    let label = match matcher.event {
        AutomationEventKind::PlayerJoin => "玩家加入",
        AutomationEventKind::PlayerLeave => "玩家退出",
        AutomationEventKind::PlayerLogin => "玩家登录",
        AutomationEventKind::PlayerChat => "玩家聊天",
        AutomationEventKind::PlayerAdvancement => "获得进度",
        AutomationEventKind::ServerReady => "启动完成",
        AutomationEventKind::ServerLag => "服务器卡顿",
        AutomationEventKind::ServerStarted => "服务器启动",
        AutomationEventKind::ServerStopped => "服务器停止",
        AutomationEventKind::ServerCrashed => "异常退出",
        AutomationEventKind::Custom => return format!("日志匹配 {}", matcher.pattern),
    };
    let mut filters = Vec::new();
    if !matcher.players.is_empty() {
        filters.push(matcher.players.join("、"));
    }
    if matcher.event == AutomationEventKind::PlayerChat && !matcher.keyword.trim().is_empty() {
        filters.push(format!("包含「{}」", matcher.keyword.trim()));
    }
    if filters.is_empty() {
        label.to_owned()
    } else {
        format!("{label}（{}）", filters.join("，"))
    }
}

/// 控制台说明里的备份内容。
fn backup_contents(contents: &[BackupContentType]) -> String {
    contents
        .iter()
        .map(|content| match content {
            BackupContentType::World => "世界",
            BackupContentType::Config => "配置",
            BackupContentType::Plugins => "插件",
            BackupContentType::Core => "核心",
            BackupContentType::Logs => "日志",
        })
        .collect::<Vec<_>>()
        .join("、")
}
