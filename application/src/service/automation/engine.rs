//! 触发规则和动作执行。

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use sealantern_contract::AutomationServiceError;
use sealantern_contract::automation::{
    AutomationAction, AutomationNotice, AutomationRun, FailureNotice, RunError, RunMessage,
    RunStatus, RunStep, RunTrigger, RunTriggerKind, RunningState, SkipReason, SkippedTrigger,
    StepPathPart, StepStatus, WhenRunning, WhenUnmet,
};
use sealantern_feature::server::InstanceDatabase;
use sealantern_feature::server::automation::store;
use tokio::sync::{broadcast, watch};

use crate::service::LogEvent;

use super::{
    Active, AutomationHost, CoreAutomationService, FAILURE_NOTICE_INTERVAL, TARGET, is_failure,
    storage_error,
};

/// 次数保护的时间窗。
const RATE_WINDOW: chrono::Duration = chrono::Duration::seconds(60);
/// 等待启动完成时检查进程是否还在的间隔。
const READY_PROCESS_CHECK: Duration = Duration::from_secs(2);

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
    }
}

pub(super) fn manual_trigger() -> RunTrigger {
    RunTrigger {
        kind: RunTriggerKind::Manual,
        event: None,
        variables: BTreeMap::new(),
    }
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

fn new_run(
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
}

impl<H: AutomationHost> CoreAutomationService<H> {
    /// 触发一次。`manual` 为手动执行：不受次数保护，正在执行时总是排队，不计入总执行次数。
    pub(super) async fn trigger(
        &self,
        task_id: &str,
        trigger: RunTrigger,
        manual: bool,
    ) -> Result<Accepted, AutomationServiceError> {
        let now = Utc::now();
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
                if !manual && slot.recent.len() as u32 >= settings.rate_limit_per_minute {
                    Decision::Skip(SkipReason::RateLimit, Some(settings.rate_limit_per_minute))
                } else if slot.active.is_some() {
                    if manual {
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
            if !manual && matches!(decision, Decision::Start(_) | Decision::Queue) {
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
        let task_name = {
            let runtime = self.runtime.lock().await;
            runtime
                .tasks
                .get(task_id)
                .map(|slot| slot.entry.name.clone())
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
        };
        context.save(&mut run).await;
        let flow = context.run_list(&mut run, &actions, &[]).await;

        let now = Utc::now();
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
            self.notice_failure(&task_id, &server_id, &run).await;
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
                next.started_at = Utc::now();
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
    async fn notice_failure(&self, task_id: &str, server_id: &str, run: &AutomationRun) {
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

    /// 按顺序执行一组动作，`prefix` 是这组动作所在的路径。
    fn run_list<'b>(
        &'b mut self,
        run: &'b mut AutomationRun,
        actions: &'b [AutomationAction],
        prefix: &'b [StepPathPart],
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
                    at: Utc::now(),
                    message: None,
                });
                let step_index = run.steps.len() - 1;
                self.save(run).await;

                let result = self.perform(action).await;
                let step = &mut run.steps[step_index];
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
                };
                self.save(run).await;
                if !matches!(flow, Flow::Continue) {
                    return flow;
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

    async fn perform(&mut self, action: &AutomationAction) -> StepResult {
        let host = self.service.host.clone();
        let server = self.server_id;
        match action {
            AutomationAction::Command { text, when_unmet, .. } => {
                match self.running().await {
                    Ok(true) => {}
                    Ok(false) => return Self::unmet(*when_unmet, "server_not_running"),
                    Err(result) => return result,
                }
                for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
                    let command = line.strip_prefix('/').unwrap_or(line);
                    if let Err(error) = host.send_command(server, command).await {
                        return StepResult::Failed(
                            RunMessage::new("command_failed").with("detail", error.detail),
                        );
                    }
                }
                StepResult::Done(None)
            }
            AutomationAction::Wait { seconds, .. } => {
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
                match host.stop(server, force_after).await {
                    Ok(()) => StepResult::Done(None),
                    Err(error) => StepResult::Failed(
                        RunMessage::new("stop_failed").with("detail", error.detail),
                    ),
                }
            }
            AutomationAction::Restart { wait_ready, timeout_seconds, .. } => {
                let logs = host.subscribe_logs();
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
            AutomationAction::End { success, .. } => StepResult::End(*success),
            // 事件、备份、通知和录制在后续步骤接入，先跳过并注明
            AutomationAction::Notify { .. }
            | AutomationAction::Backup { .. }
            | AutomationAction::Listen { .. }
            | AutomationAction::RecordStart { .. }
            | AutomationAction::RecordStop { .. } => {
                StepResult::Skipped(RunMessage::new("action_not_ready"))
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
                    Ok(event) if event.instance_id == self.server_id && is_ready_line(&event.line.line) => {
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

/// Java 版服务器启动完成那一行：`Done (12.345s)! For help, type "help"`。
fn is_ready_line(line: &str) -> bool {
    line.find("Done (")
        .is_some_and(|start| line[start..].contains(")!"))
}

#[cfg(test)]
mod ready_tests {
    use super::is_ready_line;

    #[test]
    fn recognises_the_ready_line() {
        assert!(is_ready_line(
            "[12:00:00] [Server thread/INFO]: Done (3.456s)! For help, type \"help\""
        ));
        assert!(is_ready_line("[12:00:00 INFO]: Done (12,3s)! For help, type \"help\" or \"?\""));
        assert!(!is_ready_line("[12:00:00] [Server thread/INFO]: Preparing spawn area: 85%"));
    }
}
