//! 服务器自动任务服务。
//!
//! 任务定义存在各实例的 `sl.json`，执行记录、未执行记录和计数存在实例数据库里
//! （`sealantern_feature::server::automation`）。本模块负责：
//!
//! - 把所有受信任实例的任务读进内存，并在增删改时写回 `sl.json`；
//! - 后台调度：每秒检查到期的定时任务，按控制台日志和进程状态触发事件任务；
//! - 触发规则：次数保护、正在执行时跳过或排队、排队上限、总执行次数；
//! - 执行动作、记录每一步、发提醒。
//!
//! 原型里定下的规则都在这里校验，前端的禁用和提示只是引导。

mod due;
mod engine;
mod host;
mod log_format;
mod notice;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sealantern_contract::AutomationServiceError;
use sealantern_contract::automation::{
    AutomationAction, AutomationChanged, AutomationLogFormat, AutomationNotice,
    AutomationPlannedRun, AutomationRun, AutomationRunPage, AutomationTask, AutomationTaskDraft,
    AutomationTrigger, ConditionGroup, ConditionTextError, ConditionTextParse, DraftInspection,
    LogPart, PatternTest, RunError, RunMessage, RunNowOutcome, RunStatus, RunTrigger, RunningState,
    SkippedTrigger, SkippedTriggerPage,
};
use sealantern_core::instance::InstanceId;
use sealantern_feature::config::instance::{AutomationTaskEntry, DocumentStore};
use sealantern_feature::server::automation::event::is_ready_line;
use sealantern_feature::server::automation::{
    CompiledMatcher, DraftProblem, ParsedLine, Schedule, check_draft, condition_text,
    normalize_draft, store,
};
use sealantern_feature::server::{
    InstanceDatabase, instance_database_exists, open_instance_database,
};
use tokio::sync::{Mutex, broadcast, watch};

pub use host::{AutomationHost, HostError, ServerHost};

use crate::port::{AutomationService, DequeueTarget, InstanceService};

use super::{CoreInstanceService, LogEvent, ServerLifecycleEvent};
use engine::TriggerMode;

const TARGET: &str = "sealantern.application.automation";

/// 调度检查间隔。
const TICK: Duration = Duration::from_secs(1);
/// 每隔多少次检查重新读一遍 `sl.json`（发现新导入的服务器、外部修改）。
const RELOAD_EVERY_TICKS: u32 = 30;
/// 同一任务的失败提醒间隔。
const FAILURE_NOTICE_INTERVAL: chrono::Duration = chrono::Duration::minutes(1);

/// 日程里每个任务最多列出的计划时间点数。
pub const PLANNED_PER_TASK: usize = 500;

/// 正在执行的一次。
struct Active {
    run: AutomationRun,
    progress: RunningState,
    cancel: watch::Sender<bool>,
}

/// 内存里的一个任务：定义加上运行状态。
struct Slot {
    dir: PathBuf,
    entry: AutomationTaskEntry,
    schedule: Option<Schedule>,
    /// 事件任务编译好的匹配条件。
    matcher: Option<CompiledMatcher>,
    /// 下一个还没处理的定时时间点；停用或以后不会再触发时为空。
    next_due: Option<DateTime<Utc>>,
    /// 定时任务已经处理到的时间点：之前的都触发过或记过错过。存进数据库，
    /// 软件重新运行时从它之后算错过了哪些。
    checked_until: DateTime<Utc>,
    /// `checked_until` 改了还没写进数据库。
    checked_dirty: bool,
    active: Option<Active>,
    queue: VecDeque<AutomationRun>,
    /// 过去 60 秒内被接受的自动触发，次数保护用。
    recent: VecDeque<DateTime<Utc>>,
    last_failure_notice: Option<DateTime<Utc>>,
    /// 正在删除（写 `sl.json` 期间）：不再接受触发。
    deleting: bool,
}

impl Slot {
    /// `checked_until` 是数据库里记的上次检查到的时间点（软件启动时读入），
    /// 从它之后算错过；没记过（新任务）就从现在算。
    fn new(
        dir: PathBuf,
        entry: AutomationTaskEntry,
        now: DateTime<Utc>,
        checked_until: Option<DateTime<Utc>>,
    ) -> Self {
        let mut slot = Self {
            dir,
            entry,
            schedule: None,
            matcher: None,
            next_due: None,
            checked_until: now,
            checked_dirty: false,
            active: None,
            queue: VecDeque::new(),
            recent: VecDeque::new(),
            last_failure_notice: None,
            deleting: false,
        };
        slot.reschedule(now);
        // 时钟往回调过时记下的时间会比现在晚，这时从现在算
        if let Some(checked) = checked_until.filter(|checked| *checked <= now) {
            slot.checked_until = checked;
            slot.checked_dirty = false;
            slot.next_due = match (&slot.schedule, slot.entry.enabled) {
                (Some(schedule), true) => schedule.next_after(checked),
                _ => None,
            };
        }
        slot
    }

    /// 定义变了或启停之后重新算下一次。从现在算起：停用期间、改定时之前的时间点不算错过。
    fn reschedule(&mut self, now: DateTime<Utc>) {
        self.schedule = match &self.entry.trigger {
            AutomationTrigger::Schedule { cron_expression } => {
                Schedule::parse(cron_expression).ok()
            }
            AutomationTrigger::Event(_) => None,
        };
        self.matcher = match &self.entry.trigger {
            AutomationTrigger::Event(matcher) => CompiledMatcher::new(matcher),
            AutomationTrigger::Schedule { .. } => None,
        };
        self.next_due = match (&self.schedule, self.entry.enabled) {
            (Some(schedule), true) => schedule.next_after(now),
            _ => None,
        };
        self.checked_until = now;
        self.checked_dirty = self.is_scheduled();
    }

    /// 启用中的定时任务。
    fn is_scheduled(&self) -> bool {
        self.entry.enabled && self.schedule.is_some()
    }

    fn is_busy(&self) -> bool {
        self.active.is_some() || !self.queue.is_empty()
    }

    /// 停用：正在执行的那次照常执行完，排队的移出（没开始过，不留记录）。
    fn drop_queue(&mut self) {
        self.queue.clear();
    }
}

/// 内存里一个任务的键。任务 ID 只在一台服务器里唯一：复制实例目录后，两台服务器会有
/// 同 ID 的任务，只按任务 ID 找会把它们当成同一个。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct TaskKey {
    server_id: String,
    task_id: String,
}

impl TaskKey {
    fn new(server_id: impl Into<String>, task_id: impl Into<String>) -> Self {
        Self {
            server_id: server_id.into(),
            task_id: task_id.into(),
        }
    }
}

#[derive(Default)]
struct Runtime {
    tasks: HashMap<TaskKey, Slot>,
}

struct SchedulerHandle {
    shutdown: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
    events: tokio::task::JoinHandle<()>,
}

/// 自动任务服务。
pub struct CoreAutomationService<H: AutomationHost = ServerHost> {
    me: Weak<Self>,
    instance: Arc<CoreInstanceService>,
    host: Arc<H>,
    runtime: Mutex<Runtime>,
    /// 要告诉用户的事（执行失败、未执行、“桌面通知”动作），怎么显示由宿主决定。
    notices: notice::Notices,
    changes: broadcast::Sender<AutomationChanged>,
    scheduler: Mutex<Option<SchedulerHandle>>,
    /// 每台服务器这次运行的日志格式。
    logs: std::sync::Mutex<HashMap<String, log_format::ServerLog>>,
}

fn storage_error(error: impl std::fmt::Display) -> AutomationServiceError {
    tracing::error!(target: TARGET, error = %error, "automation storage failed");
    AutomationServiceError::StorageFailed
}

/// 会提前开始监听的监听步骤（含分支里的）。
fn collect_early_listens(actions: &[AutomationAction], out: &mut Vec<String>) {
    for (index, action) in actions.iter().enumerate() {
        if AutomationAction::listens_early(actions, index) {
            out.push(action.id().to_owned());
        }
        for branch in action.branches().into_iter().flatten() {
            collect_early_listens(branch, out);
        }
    }
}

fn draft_error(problem: DraftProblem) -> AutomationServiceError {
    match problem {
        DraftProblem::OncePassed => AutomationServiceError::OncePassed,
        DraftProblem::Invalid(message) => {
            tracing::warn!(target: TARGET, message, "rejected automation task");
            AutomationServiceError::InvalidInput
        }
    }
}

impl<H: AutomationHost> CoreAutomationService<H> {
    pub fn new(instance: Arc<CoreInstanceService>, host: H) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            me: me.clone(),
            instance,
            host: Arc::new(host),
            runtime: Mutex::new(Runtime::default()),
            notices: notice::Notices::new(),
            changes: broadcast::channel(256).0,
            scheduler: Mutex::new(None),
            logs: std::sync::Mutex::new(HashMap::new()),
        })
    }

    fn changed(&self, server_id: &str, task_id: &str) {
        let _ = self.changes.send(AutomationChanged {
            server_id: server_id.to_owned(),
            task_id: task_id.to_owned(),
        });
    }

    // ------------------------------------------------------------------ 读取任务

    /// 受信任实例的目录和编号。
    async fn instance_dirs(&self) -> Result<Vec<(String, PathBuf)>, AutomationServiceError> {
        let dirs = self
            .instance
            .trusted_instance_dirs()
            .await
            .map_err(storage_error)?;
        let mut result = Vec::new();
        for dir in dirs {
            match DocumentStore::load(DocumentStore::path_for(&dir)).await {
                Ok(store) => result.push((store.get().id.as_str().to_owned(), dir)),
                Err(error) => tracing::warn!(
                    target: TARGET,
                    dir = %dir.display(),
                    error = %error,
                    "skipping instance whose document could not be loaded"
                ),
            }
        }
        Ok(result)
    }

    async fn server_dir(&self, server_id: &str) -> Result<PathBuf, AutomationServiceError> {
        let id = InstanceId::new(server_id).map_err(|_| AutomationServiceError::ServerNotFound)?;
        self.instance
            .find(&id)
            .await
            .map_err(storage_error)?
            .map(|instance| instance.directory)
            .ok_or(AutomationServiceError::ServerNotFound)
    }

    /// 把一个服务器的任务定义同步进内存，保留运行状态。
    async fn sync_server(&self, server_id: &str, dir: &Path) -> Result<(), AutomationServiceError> {
        let document = DocumentStore::load(DocumentStore::path_for(dir))
            .await
            .map_err(storage_error)?;
        let entries = document.get().automation.clone();
        let checked = self.saved_checkpoints(server_id, dir, &entries).await;
        let now = Utc::now();
        let mut runtime = self.runtime.lock().await;
        // 定义里已经没有的任务（外部删除）：没在执行就移出内存
        runtime.tasks.retain(|key, slot| {
            key.server_id != server_id
                || slot.is_busy()
                || entries.iter().any(|entry| entry.id == key.task_id)
        });
        for entry in entries {
            let key = TaskKey::new(server_id, entry.id.clone());
            match runtime.tasks.get_mut(&key) {
                Some(slot) if slot.entry != entry || slot.dir != dir => {
                    slot.entry = entry;
                    slot.dir = dir.to_path_buf();
                    slot.reschedule(now);
                }
                Some(_) => {}
                None => {
                    let checked_until = checked.get(&key.task_id).copied();
                    runtime
                        .tasks
                        .insert(key, Slot::new(dir.to_path_buf(), entry, now, checked_until));
                }
            }
        }
        Ok(())
    }

    /// 还没读进内存的定时任务上次检查到的时间点。
    async fn saved_checkpoints(
        &self,
        server_id: &str,
        dir: &Path,
        entries: &[AutomationTaskEntry],
    ) -> HashMap<String, DateTime<Utc>> {
        let fresh: Vec<String> = {
            let runtime = self.runtime.lock().await;
            entries
                .iter()
                .filter(|entry| matches!(entry.trigger, AutomationTrigger::Schedule { .. }))
                .filter(|entry| {
                    !runtime
                        .tasks
                        .contains_key(&TaskKey::new(server_id, entry.id.clone()))
                })
                .map(|entry| entry.id.clone())
                .collect()
        };
        let mut checked = HashMap::new();
        // 没有数据库文件说明从没记过
        if fresh.is_empty() || !instance_database_exists(dir) {
            return checked;
        }
        let database = match open_instance_database(dir).await {
            Ok(database) => database,
            Err(error) => {
                tracing::warn!(target: TARGET, dir = %dir.display(), error = %error, "failed to read schedule checkpoints");
                return checked;
            }
        };
        for id in fresh {
            match store::checked_until(&database, &id).await {
                Ok(Some(at)) => {
                    checked.insert(id, at);
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(target: TARGET, task_id = id, error = %error, "failed to read schedule checkpoint");
                }
            }
        }
        checked
    }

    /// 重新读所有服务器的任务。不再受信任的服务器的任务移出内存（正在执行的除外）。
    async fn reload_all(&self) -> Result<(), AutomationServiceError> {
        let servers = self.instance_dirs().await?;
        self.load_servers(&servers).await;
        Ok(())
    }

    /// 读入这些服务器的任务；不在其中的服务器的任务移出内存（正在执行的除外）。
    async fn load_servers(&self, servers: &[(String, PathBuf)]) {
        for (server_id, dir) in servers {
            if let Err(error) = self.sync_server(server_id, dir).await {
                tracing::warn!(target: TARGET, server_id, error = %error, "failed to load automation tasks");
            }
        }
        let mut runtime = self.runtime.lock().await;
        runtime.tasks.retain(|key, slot| {
            slot.is_busy() || servers.iter().any(|(id, _)| id == &key.server_id)
        });
    }

    /// 找到任务所在的目录；内存里没有时先重新读一遍。
    async fn locate(&self, key: &TaskKey) -> Result<PathBuf, AutomationServiceError> {
        {
            let runtime = self.runtime.lock().await;
            if let Some(slot) = runtime.tasks.get(key) {
                return Ok(slot.dir.clone());
            }
        }
        self.reload_all().await?;
        let runtime = self.runtime.lock().await;
        runtime
            .tasks
            .get(key)
            .map(|slot| slot.dir.clone())
            .ok_or(AutomationServiceError::TaskNotFound)
    }

    async fn database(&self, dir: &Path) -> Result<InstanceDatabase, AutomationServiceError> {
        open_instance_database(dir).await.map_err(storage_error)
    }

    /// 组装给前端的任务状态。
    async fn task_view(&self, key: &TaskKey) -> Result<AutomationTask, AutomationServiceError> {
        let task_id = key.task_id.as_str();
        let (server_id, dir, entry, next_due, running) = {
            let runtime = self.runtime.lock().await;
            let slot = runtime
                .tasks
                .get(key)
                .ok_or(AutomationServiceError::TaskNotFound)?;
            let running = slot.active.as_ref().map(|active| RunningState {
                queued: slot.queue.len() as u32,
                ..active.progress.clone()
            });
            (
                key.server_id.clone(),
                slot.dir.clone(),
                slot.entry.clone(),
                slot.next_due,
                running,
            )
        };
        let database = self.database(&dir).await?;
        let counters = store::counters(&database, task_id)
            .await
            .map_err(storage_error)?;
        let last_run = store::last_run(&database, task_id)
            .await
            .map_err(storage_error)?;
        let draft = entry.to_draft(&server_id);
        let once_passed = match &draft.trigger {
            AutomationTrigger::Schedule { cron_expression } => Schedule::parse(cron_expression)
                .is_ok_and(|schedule| {
                    schedule.is_once() && schedule.next_after(Utc::now()).is_none()
                }),
            AutomationTrigger::Event(_) => false,
        };
        Ok(AutomationTask {
            id: entry.id.clone(),
            draft,
            next_run_at: next_due,
            last_run,
            skipped_unseen: counters.skipped_unseen,
            run_count: counters.run_count,
            running,
            once_passed,
        })
    }

    /// 在 `sl.json` 里改一个任务条目；`change` 返回 `false` 表示没找到。
    async fn write_entry(
        &self,
        dir: &Path,
        change: impl FnOnce(&mut Vec<AutomationTaskEntry>) -> bool + Send,
    ) -> Result<(), AutomationServiceError> {
        let mut document = DocumentStore::load(DocumentStore::path_for(dir))
            .await
            .map_err(storage_error)?;
        let mut found = false;
        document
            .update(|document| {
                found = change(&mut document.automation);
                Ok(found)
            })
            .await
            .map_err(storage_error)?;
        if found {
            Ok(())
        } else {
            Err(AutomationServiceError::TaskNotFound)
        }
    }

    // ------------------------------------------------------------------ 调度器

    /// 启动后台调度；已经在运行时返回 `false`。
    pub async fn start_scheduler(&self) -> bool {
        let mut scheduler = self.scheduler.lock().await;
        if scheduler
            .as_ref()
            .is_some_and(|handle| !handle.task.is_finished())
        {
            return false;
        }
        let Some(service) = self.me.upgrade() else {
            return false;
        };
        let (shutdown, mut shutdown_rx) = watch::channel(false);
        let (recovered, recovered_rx) = tokio::sync::oneshot::channel::<()>();
        let events = {
            let service = service.clone();
            let shutdown_rx = shutdown_rx.clone();
            tokio::spawn(async move {
                // 恢复完再收事件，见 [`Self::recover`]
                if recovered_rx.await.is_ok() {
                    service.dispatch_events(shutdown_rx).await;
                }
            })
        };
        let task = tokio::spawn(async move {
            service.recover().await;
            let _ = recovered.send(());
            let mut ticks = 0u32;
            loop {
                tokio::select! {
                    _ = shutdown_rx.changed() => break,
                    _ = tokio::time::sleep(TICK) => {}
                }
                ticks = ticks.wrapping_add(1);
                if ticks.is_multiple_of(RELOAD_EVERY_TICKS)
                    && let Err(error) = service.reload_all().await
                {
                    tracing::warn!(target: TARGET, error = %error, "failed to reload automation tasks");
                }
                service.fire_due(Utc::now()).await;
                service.calibrate_pending().await;
            }
        });
        *scheduler = Some(SchedulerHandle { shutdown, task, events });
        true
    }

    /// 停止后台调度。正在执行的任务不等，下次启动时记为“执行中软件退出”。
    pub async fn stop_scheduler(&self) -> bool {
        let Some(handle) = self.scheduler.lock().await.take() else {
            return false;
        };
        let _ = handle.shutdown.send(true);
        let _ = handle.task.await;
        let _ = handle.events.await;
        true
    }

    /// 按控制台日志和进程状态触发事件任务，直到调度停止。
    async fn dispatch_events(&self, mut shutdown: watch::Receiver<bool>) {
        let mut logs = self.host.subscribe_logs();
        let mut lifecycle = self.host.subscribe_lifecycle();
        loop {
            let triggered = tokio::select! {
                _ = shutdown.changed() => break,
                event = logs.recv() => match event {
                    Ok(event) if event.line.source == "server" => {
                        // 只用来决定什么时候校准日志格式，聊天里伪造了也只是多发一次 list
                        if is_ready_line(&event.line.line, None) {
                            self.note_ready(&event.instance_id).await;
                        }
                        self.log_matches(&event).await
                    }
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                },
                event = lifecycle.recv() => match event {
                    Ok(event) => {
                        self.reset_log_format(&event.instance_id);
                        self.lifecycle_matches(&event).await
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                },
            };
            for (key, trigger) in triggered {
                if let Err(error) = self.trigger(&key, trigger, TriggerMode::Auto).await {
                    tracing::warn!(target: TARGET, server_id = key.server_id, task_id = key.task_id, error = %error, "event trigger failed");
                }
            }
        }
    }

    /// 这一行日志触发的任务。
    async fn log_matches(&self, event: &LogEvent) -> Vec<(TaskKey, RunTrigger)> {
        let format = self.current_log_format(&event.instance_id).await;
        let runtime = self.runtime.lock().await;
        // 这台服务器没有日志事件任务时不解析
        let mut parsed: Option<ParsedLine> = None;
        runtime
            .tasks
            .iter()
            .filter(|(key, slot)| {
                key.server_id == event.instance_id && slot.entry.enabled && !slot.deleting
            })
            .filter_map(|(key, slot)| {
                let matcher = slot
                    .matcher
                    .as_ref()
                    .filter(|matcher| !matcher.is_state_event())?;
                let line = parsed
                    .get_or_insert_with(|| ParsedLine::new(&event.line.line, format.as_deref()));
                let variables = matcher.match_line(line)?;
                Some((key.clone(), engine::event_trigger(matcher.event(), variables)))
            })
            .collect()
    }

    /// 这次进程状态变化触发的任务。
    async fn lifecycle_matches(&self, event: &ServerLifecycleEvent) -> Vec<(TaskKey, RunTrigger)> {
        let (kind, variables) = engine::lifecycle_event(&event.kind);
        let runtime = self.runtime.lock().await;
        runtime
            .tasks
            .iter()
            .filter(|(key, slot)| {
                key.server_id == event.instance_id && slot.entry.enabled && !slot.deleting
            })
            .filter_map(|(key, slot)| {
                let variables = slot.matcher.as_ref()?.match_state(kind, &variables)?;
                Some((key.clone(), engine::event_trigger(kind, variables)))
            })
            .collect()
    }

    /// 启动时：把上次退出时没执行完的记为中断，再读入任务。
    ///
    /// 顺序不能反：读入任务之后就可能开始新的执行，先读再标会把它也记成中断。
    /// 所以调度器也要等这里做完才开始收事件（[`Self::start_scheduler`]）。
    async fn recover(&self) {
        let servers = match self.instance_dirs().await {
            Ok(servers) => servers,
            Err(error) => {
                tracing::warn!(target: TARGET, error = %error, "failed to load automation tasks");
                return;
            }
        };
        let error = RunError {
            step: None,
            message: RunMessage::new("interrupted"),
        };
        for (server_id, dir) in &servers {
            // 没有数据库文件说明从没记过，不为此创建文件
            if !instance_database_exists(dir) {
                continue;
            }
            let result = match open_instance_database(dir).await {
                Ok(database) => store::interrupt_unfinished(&database, Utc::now(), &error).await,
                Err(error) => Err(error),
            };
            if let Err(error) = result {
                tracing::warn!(target: TARGET, server_id, error = %error, "failed to mark interrupted runs");
            }
        }
        self.load_servers(&servers).await;
    }

    /// 处理到期的定时任务：晚不到一分钟的照常触发，更晚的补跑或记为错过（见 [`due`]）。
    /// 处理完记下检查到的时间点。
    async fn fire_due(&self, now: DateTime<Utc>) {
        let mut work = Vec::new();
        {
            let mut runtime = self.runtime.lock().await;
            for (key, slot) in runtime.tasks.iter_mut() {
                if !slot.entry.enabled || slot.deleting {
                    continue;
                }
                let (Some(schedule), Some(first)) = (&slot.schedule, slot.next_due) else {
                    continue;
                };
                if first > now {
                    continue;
                }
                let settings = &slot.entry.settings;
                let catch_up = if settings.catch_up {
                    settings.catch_up_limit
                } else {
                    0
                };
                let times = due::collect(schedule, first, now, catch_up);
                slot.next_due = schedule.next_after(times.until);
                slot.checked_until = times.until;
                slot.checked_dirty = true;
                work.push(DueWork {
                    key: key.clone(),
                    task_name: slot.entry.name.clone(),
                    dir: slot.dir.clone(),
                    keep_runs: settings.keep_runs,
                    times,
                });
            }
        }
        for item in work {
            self.handle_due(item).await;
        }
        self.save_checkpoints().await;
    }

    async fn handle_due(&self, work: DueWork) {
        let DueWork { key, task_name, dir, keep_runs, times } = work;
        let task_id = key.task_id.as_str();
        let mut missed = times.missed;
        // 补跑；任务这期间被停用了（比如总执行次数用完）的，补不了就记为错过
        for at in times.catch_up {
            match self
                .trigger(&key, engine::catch_up_trigger(at), TriggerMode::CatchUp)
                .await
            {
                Ok(engine::Accepted::Ignored) => missed.push(at),
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(target: TARGET, task_id, error = %error, "catch-up trigger failed");
                }
            }
        }
        if !missed.is_empty()
            && let Err(error) = self
                .record_missed(task_id, &task_name, &dir, keep_runs, missed)
                .await
        {
            tracing::warn!(target: TARGET, task_id, error = %error, "failed to record missed runs");
        }
        for _ in times.on_time {
            if let Err(error) = self
                .trigger(&key, engine::schedule_trigger(), TriggerMode::Auto)
                .await
            {
                tracing::warn!(target: TARGET, task_id, error = %error, "scheduled trigger failed");
            }
        }
        self.changed(&key.server_id, task_id);
    }

    /// 一段错过合成一条记录。错过不发提醒。
    async fn record_missed(
        &self,
        task_id: &str,
        task_name: &str,
        dir: &Path,
        keep_runs: Option<u32>,
        missed: sealantern_feature::server::automation::MissedTimes,
    ) -> Result<(), AutomationServiceError> {
        let (Some(first), Some(last)) = (missed.first(), missed.last()) else {
            return Ok(());
        };
        let mut run = engine::new_run(task_id, task_name, engine::schedule_trigger(), first, false);
        run.status = RunStatus::Missed;
        run.finished_at = Some(last);
        run.missed = missed.into_segments();
        let database = self.database(dir).await?;
        store::save_run(&database, &run)
            .await
            .map_err(storage_error)?;
        if let Some(keep) = keep_runs {
            store::trim_runs(&database, task_id, keep)
                .await
                .map_err(storage_error)?;
        }
        Ok(())
    }

    /// 把改过的“检查到的时间点”写进数据库。
    async fn save_checkpoints(&self) {
        let pending: Vec<(TaskKey, PathBuf, DateTime<Utc>)> = {
            let mut runtime = self.runtime.lock().await;
            runtime
                .tasks
                .iter_mut()
                .filter(|(_, slot)| slot.checked_dirty)
                .map(|(key, slot)| {
                    slot.checked_dirty = false;
                    (key.clone(), slot.dir.clone(), slot.checked_until)
                })
                .collect()
        };
        for (key, dir, at) in pending {
            let task_id = key.task_id.as_str();
            let result = match self.database(&dir).await {
                Ok(database) => store::set_checked_until(&database, task_id, at)
                    .await
                    .map_err(storage_error),
                Err(error) => Err(error),
            };
            if let Err(error) = result {
                tracing::warn!(target: TARGET, task_id, error = %error, "failed to save schedule checkpoint");
                // 下一秒再试
                if let Some(slot) = self.runtime.lock().await.tasks.get_mut(&key) {
                    slot.checked_dirty = true;
                }
            }
        }
    }
}

/// 一个任务这次要处理的到期时间点。
struct DueWork {
    key: TaskKey,
    task_name: String,
    dir: PathBuf,
    keep_runs: Option<u32>,
    times: due::DueTimes,
}

#[async_trait]
impl<H: AutomationHost> AutomationService for CoreAutomationService<H> {
    async fn list(&self, server_id: &str) -> Result<Vec<AutomationTask>, AutomationServiceError> {
        let dir = self.server_dir(server_id).await?;
        self.sync_server(server_id, &dir).await?;
        // 按 sl.json 里的顺序
        let document = DocumentStore::load(DocumentStore::path_for(&dir))
            .await
            .map_err(storage_error)?;
        let keys: Vec<TaskKey> = {
            let runtime = self.runtime.lock().await;
            document
                .get()
                .automation
                .iter()
                .map(|entry| TaskKey::new(server_id, entry.id.clone()))
                .filter(|key| runtime.tasks.contains_key(key))
                .collect()
        };
        let mut tasks = Vec::with_capacity(keys.len());
        for key in keys {
            tasks.push(self.task_view(&key).await?);
        }
        Ok(tasks)
    }

    async fn get(
        &self,
        server_id: &str,
        task_id: &str,
    ) -> Result<Option<AutomationTask>, AutomationServiceError> {
        let key = TaskKey::new(server_id, task_id);
        match self.locate(&key).await {
            Ok(_) => self.task_view(&key).await.map(Some),
            Err(AutomationServiceError::TaskNotFound) => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn create(
        &self,
        mut draft: AutomationTaskDraft,
    ) -> Result<AutomationTask, AutomationServiceError> {
        let now = Utc::now();
        normalize_draft(&mut draft, now).map_err(draft_error)?;
        let dir = self.server_dir(&draft.server_id).await?;
        let id = uuid::Uuid::new_v4().to_string();
        let entry = AutomationTaskEntry::from_draft(id.clone(), draft.clone());
        let written = entry.clone();
        let mut document = DocumentStore::load(DocumentStore::path_for(&dir))
            .await
            .map_err(storage_error)?;
        document
            .update(move |document| {
                document.automation.push(written);
                Ok(true)
            })
            .await
            .map_err(storage_error)?;
        let key = TaskKey::new(draft.server_id.clone(), id);
        self.runtime
            .lock()
            .await
            .tasks
            .insert(key.clone(), Slot::new(dir, entry, now, None));
        self.task_view(&key).await
    }

    async fn update(
        &self,
        server_id: &str,
        task_id: &str,
        mut draft: AutomationTaskDraft,
    ) -> Result<AutomationTask, AutomationServiceError> {
        let now = Utc::now();
        if draft.server_id != server_id {
            // 任务不能换到别的服务器
            return Err(AutomationServiceError::InvalidInput);
        }
        let key = TaskKey::new(server_id, task_id);
        let dir = self.locate(&key).await?;
        normalize_draft(&mut draft, now).map_err(draft_error)?;
        let entry = AutomationTaskEntry::from_draft(task_id.to_owned(), draft);
        let written = entry.clone();
        let id = task_id.to_owned();
        // 和文件里原来那条比，不和内存里的比：写完到拿锁之间碰上定时重读，
        // 内存里已经是新的，就比不出改了名字、总执行次数
        let mut previous = None;
        self.write_entry(&dir, |entries| match entries.iter_mut().find(|item| item.id == id) {
            Some(item) => {
                previous = Some(std::mem::replace(item, written));
                true
            }
            None => false,
        })
        .await?;
        let old = previous.ok_or(AutomationServiceError::TaskNotFound)?;

        let (recount, renamed) = {
            let mut runtime = self.runtime.lock().await;
            let slot = runtime
                .tasks
                .get_mut(&key)
                .ok_or(AutomationServiceError::TaskNotFound)?;
            slot.entry = entry.clone();
            if !entry.enabled {
                slot.drop_queue();
            }
            slot.reschedule(now);
            // 修改了总执行次数，或在编辑页重新启用，都重新计数
            let recount =
                old.settings.max_runs != entry.settings.max_runs || (entry.enabled && !old.enabled);
            (recount, old.name != entry.name)
        };
        let database = self.database(&dir).await?;
        if recount {
            store::reset_run_count(&database, task_id)
                .await
                .map_err(storage_error)?;
        }
        if renamed {
            store::rename_task(&database, task_id, &entry.name)
                .await
                .map_err(storage_error)?;
        }
        self.changed(server_id, task_id);
        self.task_view(&key).await
    }

    async fn delete(&self, server_id: &str, task_id: &str) -> Result<(), AutomationServiceError> {
        let key = TaskKey::new(server_id, task_id);
        let dir = self.locate(&key).await?;
        {
            let mut runtime = self.runtime.lock().await;
            let slot = runtime
                .tasks
                .get_mut(&key)
                .ok_or(AutomationServiceError::TaskNotFound)?;
            if slot.is_busy() {
                return Err(AutomationServiceError::TaskRunning);
            }
            // 写文件时不拿着锁，这期间触发的执行会在删除之后才结束，
            // 保存记录时又把“已删除”标记改回去；所以检查的同时标上，不再接受触发
            slot.deleting = true;
        }
        let id = task_id.to_owned();
        let written = self
            .write_entry(&dir, move |entries| {
                let before = entries.len();
                entries.retain(|item| item.id != id);
                entries.len() != before
            })
            .await;
        {
            let mut runtime = self.runtime.lock().await;
            if let Err(error) = written {
                if let Some(slot) = runtime.tasks.get_mut(&key) {
                    slot.deleting = false;
                }
                return Err(error);
            }
            runtime.tasks.remove(&key);
        }
        if instance_database_exists(&dir) {
            let database = self.database(&dir).await?;
            store::mark_task_deleted(&database, task_id)
                .await
                .map_err(storage_error)?;
        }
        self.changed(server_id, task_id);
        Ok(())
    }

    async fn set_enabled(
        &self,
        server_id: &str,
        task_id: &str,
        enabled: bool,
    ) -> Result<AutomationTask, AutomationServiceError> {
        let now = Utc::now();
        let key = TaskKey::new(server_id, task_id);
        let dir = self.locate(&key).await?;
        let was_enabled = {
            let runtime = self.runtime.lock().await;
            let slot = runtime
                .tasks
                .get(&key)
                .ok_or(AutomationServiceError::TaskNotFound)?;
            if enabled
                && slot.schedule.as_ref().is_some_and(|schedule| {
                    schedule.is_once() && schedule.next_after(now).is_none()
                })
            {
                return Err(AutomationServiceError::OncePassed);
            }
            slot.entry.enabled
        };
        let id = task_id.to_owned();
        self.write_entry(&dir, move |entries| {
            match entries.iter_mut().find(|item| item.id == id) {
                Some(item) => {
                    item.enabled = enabled;
                    true
                }
                None => false,
            }
        })
        .await?;
        {
            let mut runtime = self.runtime.lock().await;
            if let Some(slot) = runtime.tasks.get_mut(&key) {
                slot.entry.enabled = enabled;
                if !enabled {
                    slot.drop_queue();
                }
                slot.reschedule(now);
            }
        }
        if enabled && !was_enabled {
            let database = self.database(&dir).await?;
            store::reset_run_count(&database, task_id)
                .await
                .map_err(storage_error)?;
        }
        self.changed(server_id, task_id);
        self.task_view(&key).await
    }

    async fn run_now(
        &self,
        server_id: &str,
        task_id: &str,
    ) -> Result<RunNowOutcome, AutomationServiceError> {
        let key = TaskKey::new(server_id, task_id);
        self.locate(&key).await?;
        let outcome = self
            .trigger(&key, engine::manual_trigger(), TriggerMode::Manual)
            .await?;
        Ok(match outcome {
            engine::Accepted::Queued => RunNowOutcome::Queued,
            _ => RunNowOutcome::Started,
        })
    }

    async fn cancel(
        &self,
        server_id: &str,
        task_id: &str,
        run_id: &str,
    ) -> Result<(), AutomationServiceError> {
        let key = TaskKey::new(server_id, task_id);
        self.locate(&key).await?;
        let runtime = self.runtime.lock().await;
        if let Some(active) = runtime
            .tasks
            .get(&key)
            .and_then(|slot| slot.active.as_ref())
            .filter(|active| active.run.id == run_id)
        {
            let _ = active.cancel.send(true);
        }
        Ok(())
    }

    async fn active_runs(
        &self,
        server_id: &str,
        task_id: &str,
    ) -> Result<Vec<AutomationRun>, AutomationServiceError> {
        let key = TaskKey::new(server_id, task_id);
        self.locate(&key).await?;
        let runtime = self.runtime.lock().await;
        let Some(slot) = runtime.tasks.get(&key) else {
            return Ok(Vec::new());
        };
        Ok(slot
            .active
            .iter()
            .map(|active| active.run.clone())
            .chain(slot.queue.iter().cloned())
            .collect())
    }

    async fn dequeue(
        &self,
        server_id: &str,
        task_id: &str,
        target: DequeueTarget,
    ) -> Result<(), AutomationServiceError> {
        let key = TaskKey::new(server_id, task_id);
        self.locate(&key).await?;
        {
            let mut runtime = self.runtime.lock().await;
            if let Some(slot) = runtime.tasks.get_mut(&key) {
                match target {
                    DequeueTarget::All => slot.queue.clear(),
                    DequeueTarget::Runs(ids) => slot.queue.retain(|run| !ids.contains(&run.id)),
                }
            }
        }
        self.changed(server_id, task_id);
        Ok(())
    }

    async fn mark_skipped_seen(
        &self,
        server_id: &str,
        task_id: &str,
    ) -> Result<(), AutomationServiceError> {
        let dir = self.locate(&TaskKey::new(server_id, task_id)).await?;
        let database = self.database(&dir).await?;
        store::clear_skipped_unseen(&database, task_id)
            .await
            .map_err(storage_error)
    }

    async fn runs(
        &self,
        server_id: &str,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Vec<AutomationRun>, AutomationServiceError> {
        let dir = self.server_dir(server_id).await?;
        let mut runs = if instance_database_exists(&dir) {
            let database = self.database(&dir).await?;
            store::runs_between(&database, from, to)
                .await
                .map_err(storage_error)?
        } else {
            Vec::new()
        };
        let runtime = self.runtime.lock().await;
        for slot in runtime
            .tasks
            .iter()
            .filter(|(key, _)| key.server_id == server_id)
            .map(|(_, slot)| slot)
        {
            if let Some(active) = &slot.active
                && let Some(stored) = runs.iter_mut().find(|run| run.id == active.run.id)
            {
                // 库里的是上一步写入的，用内存里最新的
                *stored = active.run.clone();
            }
            runs.extend(
                slot.queue
                    .iter()
                    .filter(|run| run.started_at >= from && run.started_at < to)
                    .cloned(),
            );
        }
        runs.sort_by_key(|run| run.started_at);
        Ok(runs)
    }

    async fn task_runs(
        &self,
        server_id: &str,
        task_id: &str,
        before: Option<DateTime<Utc>>,
        limit: u32,
    ) -> Result<AutomationRunPage, AutomationServiceError> {
        let dir = self.server_dir(server_id).await?;
        if !instance_database_exists(&dir) {
            return Ok(AutomationRunPage { runs: Vec::new(), has_more: false });
        }
        let database = self.database(&dir).await?;
        let limit = limit.clamp(1, 200);
        let mut runs = store::task_runs(&database, task_id, before, limit + 1)
            .await
            .map_err(storage_error)?;
        let has_more = runs.len() > limit as usize;
        runs.truncate(limit as usize);
        let runtime = self.runtime.lock().await;
        if let Some(active) = runtime
            .tasks
            .get(&TaskKey::new(server_id, task_id))
            .and_then(|slot| slot.active.as_ref())
            && let Some(stored) = runs.iter_mut().find(|run| run.id == active.run.id)
        {
            *stored = active.run.clone();
        }
        Ok(AutomationRunPage { runs, has_more })
    }

    async fn get_run(
        &self,
        server_id: &str,
        run_id: &str,
    ) -> Result<Option<AutomationRun>, AutomationServiceError> {
        {
            let runtime = self.runtime.lock().await;
            for slot in runtime
                .tasks
                .iter()
                .filter(|(key, _)| key.server_id == server_id)
                .map(|(_, slot)| slot)
            {
                if let Some(active) = slot
                    .active
                    .as_ref()
                    .filter(|active| active.run.id == run_id)
                {
                    return Ok(Some(active.run.clone()));
                }
                if let Some(run) = slot.queue.iter().find(|run| run.id == run_id) {
                    return Ok(Some(run.clone()));
                }
            }
        }
        let dir = self.server_dir(server_id).await?;
        if !instance_database_exists(&dir) {
            return Ok(None);
        }
        let database = self.database(&dir).await?;
        store::get_run(&database, run_id)
            .await
            .map_err(storage_error)
    }

    async fn skipped_triggers(
        &self,
        server_id: &str,
        task_id: &str,
        before: Option<DateTime<Utc>>,
        limit: u32,
    ) -> Result<SkippedTriggerPage, AutomationServiceError> {
        let dir = self.server_dir(server_id).await?;
        if !instance_database_exists(&dir) {
            return Ok(SkippedTriggerPage { items: Vec::new(), has_more: false });
        }
        let database = self.database(&dir).await?;
        let limit = limit.clamp(1, 200);
        let mut items = store::task_skips(&database, task_id, before, limit + 1)
            .await
            .map_err(storage_error)?;
        let has_more = items.len() > limit as usize;
        items.truncate(limit as usize);
        Ok(SkippedTriggerPage { items, has_more })
    }

    async fn skipped_between(
        &self,
        server_id: &str,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Vec<SkippedTrigger>, AutomationServiceError> {
        let dir = self.server_dir(server_id).await?;
        if !instance_database_exists(&dir) {
            return Ok(Vec::new());
        }
        let database = self.database(&dir).await?;
        store::skips_between(&database, from, to)
            .await
            .map_err(storage_error)
    }

    async fn planned_between(
        &self,
        server_id: &str,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Vec<AutomationPlannedRun>, AutomationServiceError> {
        let dir = self.server_dir(server_id).await?;
        let start = from.max(Utc::now());
        if start >= to {
            return Ok(Vec::new());
        }
        let tasks: Vec<(String, String, Schedule, Option<u32>)> = {
            let runtime = self.runtime.lock().await;
            runtime
                .tasks
                .iter()
                .filter(|(key, slot)| key.server_id == server_id && slot.entry.enabled)
                .filter_map(|(key, slot)| {
                    let schedule = slot.schedule.clone()?;
                    Some((
                        key.task_id.clone(),
                        slot.entry.name.clone(),
                        schedule,
                        slot.entry.settings.max_runs,
                    ))
                })
                .collect()
        };
        let database = if instance_database_exists(&dir) {
            Some(self.database(&dir).await?)
        } else {
            None
        };
        let mut planned = Vec::new();
        for (task_id, task_name, schedule, max_runs) in tasks {
            let mut limit = PLANNED_PER_TASK;
            if let Some(max_runs) = max_runs {
                let used = match &database {
                    Some(database) => {
                        store::counters(database, &task_id)
                            .await
                            .map_err(storage_error)?
                            .run_count
                    }
                    None => 0,
                };
                limit = limit.min(max_runs.saturating_sub(used) as usize);
            }
            let mut after = start;
            for _ in 0..limit {
                let Some(at) = schedule.next_after(after).filter(|at| *at < to) else {
                    break;
                };
                planned.push(AutomationPlannedRun {
                    task_id: task_id.clone(),
                    task_name: task_name.clone(),
                    at,
                });
                after = at;
            }
        }
        planned.sort_by_key(|item| item.at);
        Ok(planned)
    }

    async fn log_format(
        &self,
        server_id: &str,
    ) -> Result<AutomationLogFormat, AutomationServiceError> {
        self.log_format_view(server_id).await
    }

    async fn set_log_prefix(
        &self,
        server_id: &str,
        prefix: Option<String>,
    ) -> Result<AutomationLogFormat, AutomationServiceError> {
        CoreAutomationService::set_log_prefix(self, server_id, prefix).await
    }

    fn test_log_prefix(&self, prefix: &str, lines: Vec<String>) -> PatternTest {
        self.prefix_test(prefix, lines)
    }

    async fn test_pattern(
        &self,
        server_id: &str,
        part: LogPart,
        pattern: &str,
        lines: Vec<String>,
    ) -> Result<PatternTest, AutomationServiceError> {
        self.pattern_test(server_id, part, pattern, lines).await
    }

    fn inspect_draft(&self, draft: &AutomationTaskDraft) -> DraftInspection {
        let now = Utc::now();
        let next_run_at = match &draft.trigger {
            AutomationTrigger::Schedule { cron_expression } => Schedule::parse(cron_expression)
                .ok()
                .and_then(|schedule| schedule.next_after(now)),
            AutomationTrigger::Event(_) => None,
        };
        let mut early_listens = Vec::new();
        collect_early_listens(&draft.actions, &mut early_listens);
        DraftInspection {
            issues: check_draft(draft, now),
            next_run_at,
            early_listens,
        }
    }

    fn format_condition(&self, condition: &ConditionGroup) -> String {
        condition_text::format(condition)
    }

    fn parse_condition(&self, text: &str) -> ConditionTextParse {
        match condition_text::parse(text) {
            Ok(condition) => ConditionTextParse { condition: Some(condition), error: None },
            Err(error) => ConditionTextParse {
                condition: None,
                error: Some(ConditionTextError {
                    line: error.line,
                    column: error.column,
                    message: error.message,
                }),
            },
        }
    }

    fn subscribe_notices(&self) -> broadcast::Receiver<AutomationNotice> {
        self.notices.subscribe()
    }

    fn notices_ready(&self) {
        self.notices.ready();
    }

    fn subscribe_changes(&self) -> broadcast::Receiver<AutomationChanged> {
        self.changes.subscribe()
    }
}

/// 结束状态是否算失败（发失败提醒用）。
fn is_failure(status: RunStatus) -> bool {
    matches!(status, RunStatus::Failed)
}
