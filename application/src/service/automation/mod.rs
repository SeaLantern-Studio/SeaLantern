//! 服务器自动任务服务。
//!
//! 任务定义一个任务一个 YAML 文件，在各实例的 `.sealantern/automation/tasks/` 下；执行记录、
//! 未执行记录和计数存在实例数据库里（`sealantern_feature::server::automation`）。本模块负责：
//!
//! - 把所有受信任实例的任务读进内存，并在增删改时写回任务文件；软件外面改了文件
//!   （每两秒看一次）也会读进来，写坏的文件不运行、报告出来，改好后自动恢复；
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
mod restore;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, FixedOffset, Local, Utc};
use sealantern_contract::AutomationServiceError;
use sealantern_contract::automation::{
    AutomationAction, AutomationChanged, AutomationEventKind, AutomationFileProblem,
    AutomationLogFormat, AutomationNotice, AutomationPlannedRun, AutomationRun, AutomationRunPage,
    AutomationTask, AutomationTaskDraft, AutomationTrigger, ConditionGroup, ConditionTextParse,
    DraftInspection, LogPart, PageCursor, PatternTest, RunError, RunMessage, RunNowOutcome,
    RunStatus, RunTrigger, RunningState, SkippedTrigger, SkippedTriggerPage, WhenRunning,
};
use sealantern_core::instance::InstanceId;
use sealantern_feature::config::instance::DocumentStore;
use sealantern_feature::server::automation::event::{EventVariables, ready_line};
use sealantern_feature::server::automation::task_file::renumber_ids;
use sealantern_feature::server::automation::task_store::{self, Fingerprint, TaskFile};
use sealantern_feature::server::automation::{
    AutomationTaskEntry, CompiledMatcher, DraftProblem, FileProblem, INTERVAL_MAX_MINUTES,
    MissedTimes, ONCE_PASSED, ParsedLine, Schedule, TASK_TOO_LARGE, check_draft, condition_text,
    draft_variables, local_time_zone, loops_without_wait, normalize_draft, store,
};
use sealantern_feature::server::{
    InstanceDatabase, instance_database_exists, open_instance_database,
};
use tokio::sync::{Mutex, broadcast, watch};

pub use host::{AutomationHost, HostError, ServerHost};

use crate::host::HostCapabilities;
use crate::port::{AutomationService, DequeueTarget, InstanceService};

use super::{CoreInstanceService, LogEvent, ServerLifecycleEvent, ServerLifecycleKind};
use engine::TriggerMode;

const TARGET: &str = "sealantern.application.automation";

/// 调度检查间隔。
const TICK: Duration = Duration::from_secs(1);
/// 每隔多少次检查重新读一遍所有服务器（发现新导入的、不再受信任的服务器）。
const RELOAD_EVERY_TICKS: u32 = 30;
/// 每隔多少次检查看一眼任务文件有没有被软件外面改过（比修改时间和大小，变了才读内容）。
const FILE_CHECK_EVERY_TICKS: u32 = 2;
/// 同一任务的失败提醒间隔。
const FAILURE_NOTICE_INTERVAL: chrono::Duration = chrono::Duration::minutes(1);

/// 日程里每个任务最多算多少个计划时间点：每分钟一次的任务够算一个月；
/// 更频繁的（每秒）超出部分不列。按等间隔的时间段返回，所以数量多也不占地方。
pub const PLANNED_PER_TASK: usize = 50_000;

/// 正在执行的一次。
struct Active {
    run: AutomationRun,
    progress: RunningState,
    cancel: watch::Sender<bool>,
    /// 是因为恢复备份取消的（见 [`engine::CancelSignal`]）。
    for_restore: Arc<AtomicBool>,
}

/// 任务对应的文件。
#[derive(Debug, Clone, PartialEq, Eq)]
struct SlotFile {
    path: PathBuf,
    /// 文件内容的版本号（见 [`AutomationTask::revision`]）。
    revision: String,
    created: DateTime<FixedOffset>,
}

/// 内存里的一个任务：定义加上运行状态。
struct Slot {
    dir: PathBuf,
    file: SlotFile,
    entry: AutomationTaskEntry,
    schedule: Option<Schedule>,
    /// 事件任务编译好的匹配条件。
    matcher: Option<CompiledMatcher>,
    /// 下一个还没处理的定时时间点；停用或以后不会再触发时为空。
    next_due: Option<DateTime<Utc>>,
    /// 定时任务已经处理到的时间点：之前的都触发过或记过错过。存进数据库，
    /// 软件重新运行时从它之后算错过了哪些。
    checked_until: DateTime<Utc>,
    /// 检查到的时间点重设过（新建、启停、改定时、时钟往回调、恢复备份后），还没写进数据库
    /// （[`CoreAutomationService::write_resets`]）。写下之前不开始处理新的到期时间：重设和
    /// 处理进度按先后写，不会互相盖掉。
    reset_pending: bool,
    /// 因总执行次数用完自动停用（和用户停用不同）：不再接受新的自动触发，但已经占了名额、
    /// 还没开始的定时计划时间（排着的、重新启动后的 `carried`）照常按规则处理。
    quota_stopped: bool,
    active: Option<Active>,
    queue: VecDeque<AutomationRun>,
    /// 过去 60 秒内被接受的自动触发，次数保护用。
    recent: VecDeque<DateTime<Utc>>,
    last_failure_notice: Option<DateTime<Utc>>,
    /// 正在删除（删文件期间）：不再接受触发。
    deleting: bool,
    /// 文件写坏了：不再接受触发，正在执行的那次跑完后移出内存（文件改好后重新读入）。
    broken: bool,
    /// 正在后台推算错过的时间点（见 [`CoreAutomationService::fire_due`]）：推算期间不再
    /// 发起新的推算；设成真就让推算中途停下（定义变了、任务没了）。
    computing: Option<Arc<AtomicBool>>,
    /// 定时相关的定义（触发方式、启停）每变一次加一：后台推算回来时对一下，变过就不用了。
    schedule_version: u64,
    /// 已经开始执行的自动触发次数（和数据库里的一样，第一次用到时读入）。总执行次数只记它，
    /// 排队中的不计数但占名额（[`Self::quota_used`]）。
    started: Option<u32>,
    /// 软件上次退出时还在排队、没开始的计划时间（[`store::SavedProgress::pending`]）：下一次
    /// 处理到期时间时一起按补跑、错过的规则重算，算完清空。启用着的只带不晚于检查到的时间点的，
    /// 因次数用完停用的全部带上（见 [`Slot::new`]）。
    carried: Vec<DateTime<Utc>>,
}

/// 任务定义里和总执行次数有关的部分（见 [`store::SeenLimits`]）。
fn seen_of(entry: &AutomationTaskEntry) -> store::SeenLimits {
    store::SeenLimits {
        enabled: entry.enabled,
        max_runs: entry.settings.max_runs,
    }
}

/// 补跑开关或补跑次数变了（见 [`Slot::catch_up_changed`]）。
fn catch_up_changed(old: &AutomationTaskEntry, new: &AutomationTaskEntry) -> bool {
    old.settings.catch_up != new.settings.catch_up
        || old.settings.catch_up_limit != new.settings.catch_up_limit
}

/// 任务移出内存（删除、文件没了、服务器不在了）时，还在后台推算的错过时间点也停下。
impl Drop for Slot {
    fn drop(&mut self) {
        self.stop_computing();
    }
}

impl Slot {
    /// `saved` 是数据库里记的处理进度（软件启动、文件放回来时读入），从它之后算错过；
    /// 没记过（新任务）、用户停用了的从现在算。
    fn new(
        dir: PathBuf,
        file: SlotFile,
        entry: AutomationTaskEntry,
        now: DateTime<Utc>,
        saved: Option<store::SavedProgress>,
    ) -> Self {
        let mut slot = Self {
            dir,
            file,
            entry,
            schedule: None,
            matcher: None,
            next_due: None,
            checked_until: now,
            reset_pending: false,
            quota_stopped: false,
            active: None,
            queue: VecDeque::new(),
            recent: VecDeque::new(),
            last_failure_notice: None,
            deleting: false,
            broken: false,
            started: None,
            computing: None,
            schedule_version: 0,
            carried: Vec::new(),
        };
        slot.reschedule(now);
        // 时钟往回调过时记下的时间会比现在晚，这时从现在算。用户停用的不接着算；因次数用完
        // 停用的接着处理已经占了名额的
        if let Some(saved) = saved.filter(|saved| saved.checked_until <= now)
            && (slot.is_scheduled() || (!slot.entry.enabled && saved.quota_stopped))
        {
            slot.checked_until = saved.checked_until;
            slot.reset_pending = false;
            slot.quota_stopped = !slot.entry.enabled;
            slot.next_due = match (&slot.schedule, slot.entry.enabled) {
                (Some(schedule), true) => schedule.next_after(saved.checked_until),
                _ => None,
            };
            // 启用着的从检查到的时间点往后重新推算，晚于它的排队会再算到，只带上不晚于它的；
            // 因次数用完停用的不再推算，排着的都带上
            slot.carried = if slot.entry.enabled {
                let checked = saved.checked_until;
                saved
                    .pending
                    .into_iter()
                    .filter(|at| *at <= checked)
                    .collect()
            } else {
                saved.pending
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
        // 停用、改成事件触发也要写：把记着的时间点清掉，之后（哪怕是软件关着时在文件里）
        // 重新启用，都从那时算起，停用期间的时间点不算错过。用户改了启停或定时，就不再是
        // 因次数用完停用
        self.reset_pending = true;
        self.quota_stopped = false;
        self.carried.clear();
        self.stop_computing();
        self.schedule_version += 1;
    }

    /// 补跑设置（开关、次数）变了：正在后台推算的错过时间点是按旧设置算的，不用了。
    /// 下次时间和检查到的时间点都不动，下一秒按新设置从原来的地方重新算；
    /// 已经开始的执行不受影响。
    fn catch_up_changed(&mut self) {
        self.stop_computing();
    }

    /// 让正在后台推算的错过时间点停下（结果也不会再用）。
    fn stop_computing(&mut self) {
        if let Some(abort) = self.computing.take() {
            abort.store(true, Ordering::Relaxed);
        }
    }

    /// 启用中的定时任务。
    fn is_scheduled(&self) -> bool {
        self.entry.enabled && self.schedule.is_some()
    }

    /// 数据库里要记的检查到的时间点：启用中的定时任务、因次数用完停用（还要处理已占名额的）
    /// 的记现在的；其余的不用接着算，为空。
    fn progress_point(&self) -> Option<DateTime<Utc>> {
        (self.is_scheduled() || (self.quota_stopped && self.schedule.is_some()))
            .then_some(self.checked_until)
    }

    /// 还在队列里、正在执行的定时计划时间。
    fn planned_in_memory(&self) -> impl Iterator<Item = DateTime<Utc>> + '_ {
        self.active
            .iter()
            .map(|active| &active.run)
            .chain(self.queue.iter())
            .filter_map(|run| run.trigger.planned_at)
    }

    /// 正在删除、文件写坏了的不再接受触发。
    fn accepts_triggers(&self) -> bool {
        !self.deleting && !self.broken
    }

    fn is_busy(&self) -> bool {
        self.active.is_some() || !self.queue.is_empty()
    }

    /// 任务文件写坏、没了，或服务器不再可用，而这个任务还在执行：这次跑完，排队的移出，
    /// 不再接受触发。文件恢复正常后读文件时清掉标记、重新算下次时间。
    fn stop_triggers(&mut self) {
        self.broken = true;
        self.drop_queue();
        self.next_due = None;
        self.stop_computing();
    }

    /// 正在执行时，现在手动执行能不能排到后面：设成排队等待、队列没满。
    fn can_enqueue(&self) -> bool {
        self.entry.settings.when_running == WhenRunning::Queue
            && (self.queue.len() as u32) < self.entry.settings.queue_limit
    }

    /// 总执行次数用掉的名额：已经开始的，加上排队中的自动触发（手动立即执行不计）。
    /// `started_in_database` 是内存里还没有次数时用的数据库值。
    fn quota_used(&self, started_in_database: u32) -> u32 {
        let queued = self
            .queue
            .iter()
            .filter(|run| {
                run.trigger.kind != sealantern_contract::automation::RunTriggerKind::Manual
            })
            .count() as u32;
        self.started.unwrap_or(started_in_database) + queued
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
    /// 每台服务器读不出来的文件。
    problems: HashMap<String, Vec<AutomationFileProblem>>,
    /// 上次读到的各服务器任务文件夹指纹，没变就不重新读。
    fingerprints: HashMap<String, Fingerprint>,
    /// 受信任的服务器（上次全部重读时的），每两秒看它们的文件有没有变。
    servers: Vec<(String, PathBuf)>,
    /// 已经记过日志的坏文件（服务器、文件、版本号），同一个问题只记一次。
    logged_problems: HashSet<(String, String, String)>,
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
    /// 所有服务器的所有任务的运行状态，一把锁管全部。
    ///
    /// 规矩：拿着它的时候不做 IO（读写文件、数据库、发命令，以及任何要 `.await` 别的东西的事），
    /// 也不做大量计算（比如逐个推算定时时间点）；锁里只读写内存，要用的先复制出来，放开锁再做。
    /// 不然别的任务的触发、页面刷新、保存都要等它。推算错过的时间点见 [`Self::fire_due`]。
    runtime: Mutex<Runtime>,
    /// 要告诉用户的事（执行失败、未执行、“桌面通知”动作），怎么显示由宿主决定。
    notices: notice::Notices,
    changes: broadcast::Sender<AutomationChanged>,
    scheduler: Mutex<Option<SchedulerHandle>>,
    /// 这次软件启动的时间：比它早开始、还标着执行中的记录是上次没跑完的。
    process_started: DateTime<Utc>,
    /// 宿主有哪些能力（入口说明）：没有桌面时「桌面通知」动作记为跳过。
    capabilities: HostCapabilities,
    /// 读文件到改内存、写文件到改内存都在这把锁里做：定时重读不会拿旧内容盖掉刚做的修改。
    /// 不要在拿着它的时候再调 `sync_server`、`locate`（会死锁）。
    sync_lock: Mutex<()>,
    /// 每台服务器这次运行的日志格式。
    logs: std::sync::Mutex<HashMap<String, log_format::ServerLog>>,
    /// 每台服务器一把备份锁：两个任务同时备份同一台（尤其是「先停服务器、备份完再启动」）时
    /// 一个做完另一个再做，不然一个刚启动回来，另一个的备份就因为服务器在运行而失败。
    backups: std::sync::Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// 每个任务的已执行次数怎么加、怎么清零（见 [`RunCounter`]）。按任务记，不随内存里的任务
    /// 移出、放回而变（文件移走又放回来时，之前开始的那次还要按原来的代号加）。
    run_counters: std::sync::Mutex<HashMap<TaskKey, Arc<RunCounter>>>,
    /// 每台服务器的恢复备份进展、门和自动开服的先后（见 [`restore`]）。
    restores: std::sync::Mutex<HashMap<String, Arc<restore::ServerRestore>>>,
    /// 写重设的检查到的时间点（[`Self::write_resets`]）一次一个：同一个任务先后两次重设，
    /// 后一次不会被前一次晚到的写入盖掉。
    reset_lock: Mutex<()>,
}

/// 一个任务已执行次数的先后顺序。
///
/// 开始执行时先在内存里加（在 `runtime` 锁里），数据库里的放开锁之后才加；清零是先清数据库
/// 再清内存。两件事中间可能插进对方：清零之前开始的那一次，数据库里的 +1 迟到、落在清零之后，
/// 重启后就少跑一次。所以：
/// - 加数据库里的次数、清零（从清数据库到内存也清零）都拿着 `serial`，同一个任务的按先后来；
/// - 清零时 `epoch` 加一（和内存清零在同一次 `runtime` 锁里），开始执行时在锁里记下当时的值，
///   加数据库时已经不是这个值，说明这次算清零之前的，不再加。用完次数自动停用同样要对上它。
///
/// 锁的顺序：`sync_lock` → `serial` → `runtime`。只锁这一个任务，别的任务、别的服务器不等。
#[derive(Default)]
struct RunCounter {
    serial: Arc<Mutex<()>>,
    epoch: AtomicU64,
}

impl RunCounter {
    fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::SeqCst)
    }

    /// 清零了（和内存里清零在同一次 `runtime` 锁里调）。
    fn recounted(&self) {
        self.epoch.fetch_add(1, Ordering::SeqCst);
    }
}

fn storage_error(error: impl std::fmt::Display) -> AutomationServiceError {
    tracing::error!(target: TARGET, error = %error, "automation storage failed");
    AutomationServiceError::StorageFailed
}

/// 写任务文件失败：写出来会太大时说清楚（没有写，原来的文件不变），其余的算读写失败。
fn save_error(error: task_store::TaskStoreError) -> AutomationServiceError {
    match error {
        task_store::TaskStoreError::TooLarge(_) => AutomationServiceError::TaskTooLarge,
        other => storage_error(other),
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
    pub fn new(
        instance: Arc<CoreInstanceService>,
        host: H,
        capabilities: HostCapabilities,
    ) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            me: me.clone(),
            instance,
            host: Arc::new(host),
            runtime: Mutex::new(Runtime::default()),
            notices: notice::Notices::new(),
            changes: broadcast::channel(256).0,
            scheduler: Mutex::new(None),
            process_started: Utc::now(),
            capabilities,
            sync_lock: Mutex::new(()),
            logs: std::sync::Mutex::new(HashMap::new()),
            backups: std::sync::Mutex::new(HashMap::new()),
            run_counters: std::sync::Mutex::new(HashMap::new()),
            restores: std::sync::Mutex::new(HashMap::new()),
            reset_lock: Mutex::new(()),
        })
    }

    /// 这个任务的 [`RunCounter`]。
    fn run_counter(&self, key: &TaskKey) -> Arc<RunCounter> {
        let mut counters = self
            .run_counters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        counters.entry(key.clone()).or_default().clone()
    }

    /// 这台服务器的备份锁（见 `backups`）。
    fn backup_lock(&self, server_id: &str) -> Arc<Mutex<()>> {
        let mut locks = self
            .backups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        locks.entry(server_id.to_owned()).or_default().clone()
    }

    /// 宿主有没有桌面（[`HostCapabilities::desktop`]）：「桌面通知」动作没有桌面时记为跳过。
    fn has_desktop(&self) -> bool {
        self.capabilities.desktop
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

    /// 把一个服务器的任务文件同步进内存，保留运行状态。
    async fn sync_server(&self, server_id: &str, dir: &Path) -> Result<(), AutomationServiceError> {
        let _sync = self.sync_lock.lock().await;
        self.sync_server_locked(server_id, dir).await
    }

    /// [`Self::sync_server`]，调用方已经拿着 `sync_lock`。
    async fn sync_server_locked(
        &self,
        server_id: &str,
        dir: &Path,
    ) -> Result<(), AutomationServiceError> {
        let fingerprint = task_store::fingerprint(dir).await;
        let first_time = !self
            .runtime
            .lock()
            .await
            .fingerprints
            .contains_key(server_id);
        if first_time && instance_database_exists(dir) {
            // 软件启动后才读到的服务器（后来导入、信任的）：上次没跑完的记录也标成中断
            self.interrupt_stale_runs(server_id, dir).await;
        }
        // 上次删除到一半软件退出了：暂放的文件先放回去（拿着 `sync_lock`，不会碰到正在删的）；
        // 放不回去的留着，列成文件问题
        let left_over = task_store::recover_removals(dir).await;
        let files = task_store::scan(dir).await.map_err(storage_error)?;
        let now = Utc::now();
        let mut loaded = load_files(server_id, files, now);
        loaded
            .problems
            .extend(left_over.into_iter().map(left_over_problem));
        // 还没读进内存的任务要先读它的历史（处理进度、上次看到的启停）。读不出来时先不读进来，
        // 下次重读时再试：当成没有历史会从现在算起，把错过的、排着队的都丢掉
        let fresh: Vec<String> = {
            let runtime = self.runtime.lock().await;
            loaded
                .good
                .iter()
                .map(|(entry, _)| entry.id.clone())
                .filter(|id| {
                    !runtime
                        .tasks
                        .contains_key(&TaskKey::new(server_id, id.clone()))
                })
                .collect()
        };
        let seen = self.seen_limits(dir).await;
        let (mut checked, mut unreadable) = self.saved_checkpoints(dir, &loaded.good, &fresh).await;
        // 软件上次看到的启用状态和总执行次数（见 `store::SeenLimits`）
        let seen = seen.unwrap_or_else(|| {
            unreadable.extend(fresh.iter().cloned());
            HashMap::new()
        });
        if !unreadable.is_empty() {
            tracing::warn!(target: TARGET, server_id, tasks = ?unreadable, "could not read saved progress; these tasks are loaded on the next reload");
            loaded
                .good
                .retain(|(entry, _)| !unreadable.contains(&entry.id));
        }
        let entries: Vec<AutomationTaskEntry> =
            loaded.good.iter().map(|(entry, _)| entry.clone()).collect();
        // 要重新计数的（停用改成启用、改了总执行次数）：在内存里的和内存里的比；不在的（软件刚
        // 打开、文件刚放回来）和数据库里记的比，只是文件移走又放回来、启停没变的不清零。
        // 拿着这些任务的计数顺序锁，先清数据库，下面改内存时再清零（见 `RunCounter`）。
        // 拿着 `sync_lock`，这期间别的地方不会改内存里的任务定义
        let recount: HashSet<String> = {
            let runtime = self.runtime.lock().await;
            entries
                .iter()
                .filter(|entry| {
                    let now = seen_of(entry);
                    match runtime
                        .tasks
                        .get(&TaskKey::new(server_id, entry.id.clone()))
                    {
                        Some(slot) => seen_of(&slot.entry).recount_for(now),
                        None => seen.get(&entry.id).is_some_and(|was| was.recount_for(now)),
                    }
                })
                .map(|entry| entry.id.clone())
                .collect()
        };
        let mut serials = Vec::new();
        for task_id in &recount {
            let counter = self.run_counter(&TaskKey::new(server_id, task_id.clone()));
            serials.push(counter.serial.clone().lock_owned().await);
        }
        // 没有数据库时还没有计数，不用清
        if !recount.is_empty() && instance_database_exists(dir) {
            match self.database(dir).await {
                Ok(database) => {
                    for entry in entries.iter().filter(|entry| recount.contains(&entry.id)) {
                        if let Err(error) =
                            store::record_seen(&database, &entry.id, seen_of(entry), true).await
                        {
                            tracing::warn!(target: TARGET, task_id = entry.id, error = %error, "failed to reset the run count");
                        }
                    }
                }
                Err(error) => {
                    tracing::warn!(target: TARGET, server_id, error = %error, "failed to reset run counts");
                }
            }
        }
        let mut vanished = Vec::new();
        let mut appeared = Vec::new();
        let mut broken = Vec::new();
        let files_changed;
        {
            let mut runtime = self.runtime.lock().await;
            let runtime = &mut *runtime;
            let good: HashSet<String> = entries.iter().map(|entry| entry.id.clone()).collect();
            runtime.tasks.retain(|key, slot| {
                if key.server_id != server_id || good.contains(&key.task_id) {
                    return true;
                }
                if loaded.known_ids.contains(&key.task_id) {
                    // 文件写坏了：和停用一样，正在执行的那次跑完，排队的移出；不再触发
                    if slot.is_busy() {
                        slot.stop_triggers();
                        return true;
                    }
                    // 和停用一样：修好后从那时算起，写坏期间的时间点不算错过
                    broken.push(key.task_id.clone());
                    return false;
                }
                // 文件没了（手删、恢复了旧备份）：没在执行就移出内存，记录标成已删除。
                // 正在执行的和文件写坏一样：这次跑完，排队的移出，不再触发；跑完后下一次读文件时移出
                if slot.is_busy() {
                    slot.stop_triggers();
                    return true;
                }
                vanished.push(key.task_id.clone());
                false
            });
            for (entry, file) in loaded.good {
                let key = TaskKey::new(server_id, entry.id.clone());
                match runtime.tasks.get_mut(&key) {
                    Some(slot) => {
                        // 和定时无关的修改（改名、改动作）不重算下次时间，免得刚好到点时漏掉一次
                        let timing_changed = slot.entry.trigger != entry.trigger
                            || slot.entry.enabled != entry.enabled
                            || slot.broken;
                        // 在文件里改启用、总执行次数，和在软件里改一样：停用时排队的移出，
                        // 重新启用或改了次数就重新计数（否则用完次数自动停用的任务手动改回
                        // 启用后，所有触发都被悄悄忽略）
                        // （用完次数自动停用时内存里已经是停用，不算这种变化，排队的照样执行）
                        if slot.entry.enabled && !entry.enabled {
                            slot.drop_queue();
                        }
                        // 数据库里已经清零了（见上面的 `recount`）
                        if recount.contains(&key.task_id) {
                            self.run_counter(&key).recounted();
                            slot.started = Some(0);
                        }
                        if catch_up_changed(&slot.entry, &entry) {
                            slot.catch_up_changed();
                        }
                        slot.file = file;
                        slot.entry = entry;
                        slot.dir = dir.to_path_buf();
                        slot.broken = false;
                        if timing_changed {
                            slot.reschedule(now);
                        }
                    }
                    None => {
                        // 软件上次看到它是停用的、现在是启用（软件关着时在文件里重新启用）：
                        // 和在软件里重新启用一样从现在算起，停用期间的时间点不算错过、不补跑
                        let reenabled =
                            entry.enabled && seen.get(&key.task_id).is_some_and(|was| !was.enabled);
                        let saved = if reenabled {
                            None
                        } else {
                            checked.remove(&key.task_id)
                        };
                        appeared.push(key.task_id.clone());
                        let mut slot = Slot::new(dir.to_path_buf(), file, entry, now, saved);
                        if recount.contains(&key.task_id) {
                            self.run_counter(&key).recounted();
                            slot.started = Some(0);
                        }
                        runtime.tasks.insert(key, slot);
                    }
                }
            }
            for problem in &loaded.problems {
                let mark = (server_id.to_owned(), problem.file.clone(), format!("{problem:?}"));
                if runtime.logged_problems.insert(mark) {
                    tracing::warn!(
                        target: TARGET,
                        server_id,
                        file = problem.file,
                        line = problem.line,
                        column = problem.column,
                        code = problem.message.code,
                        params = ?problem.message.params,
                        "automation task file has problems; the task will not run until it is fixed"
                    );
                }
            }
            runtime
                .problems
                .insert(server_id.to_owned(), loaded.problems);
            let previous = runtime
                .fingerprints
                .insert(server_id.to_owned(), fingerprint.clone());
            files_changed = previous.as_ref() != Some(&fingerprint);
        }
        // 内存里也清零了，加次数的可以接着来
        drop(serials);
        if (!vanished.is_empty() || !appeared.is_empty()) && instance_database_exists(dir) {
            self.update_deleted_marks(dir, &vanished, &appeared).await;
        }
        if !broken.is_empty()
            && instance_database_exists(dir)
            && let Ok(database) = self.database(dir).await
        {
            for task_id in &broken {
                if let Err(error) = store::reset_progress(&database, task_id, None, &[]).await {
                    tracing::warn!(target: TARGET, task_id, error = %error, "failed to clear the schedule checkpoint");
                }
            }
        }
        // 其余和上次记的不一样的（第一次记、停用了）记下这次看到的启用状态和总执行次数
        let to_record: Vec<&AutomationTaskEntry> = entries
            .iter()
            .filter(|entry| !recount.contains(&entry.id))
            .filter(|entry| seen.get(&entry.id) != Some(&seen_of(entry)))
            .collect();
        if !to_record.is_empty()
            && instance_database_exists(dir)
            && let Ok(database) = self.database(dir).await
        {
            for entry in to_record {
                if let Err(error) =
                    store::record_seen(&database, &entry.id, seen_of(entry), false).await
                {
                    tracing::warn!(target: TARGET, task_id = entry.id, error = %error, "failed to record the run limits");
                }
            }
        }
        // 新读进来的、启停或定时改了的：处理进度的重设马上写下
        self.write_resets(Some(server_id)).await;
        // 文件夹和上次读时不一样（软件外面改过）：这台服务器的列表整个刷新（任务 id 为空）。
        // 不管是谁读到的——每两秒的检查、定时的完整重读，还是打开任务时顺便读的——都要通知，
        // 不然被别的读法先读到了，界面就一直是旧的
        if files_changed {
            self.changed(server_id, "");
        }
        Ok(())
    }

    /// 比这次软件启动早开始、还标着执行中的记录（上次退出时没跑完）标成中断。
    async fn interrupt_stale_runs(&self, server_id: &str, dir: &Path) {
        let error = RunError {
            step: None,
            message: RunMessage::new("interrupted"),
        };
        let result = match open_instance_database(dir).await {
            Ok(database) => {
                store::interrupt_unfinished(&database, self.process_started, &error).await
            }
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            tracing::warn!(target: TARGET, server_id, error = %error, "failed to mark interrupted runs");
        }
    }

    /// 文件没了的任务把记录标成已删除；（恢复备份等）又出现的去掉标记。
    async fn update_deleted_marks(&self, dir: &Path, vanished: &[String], appeared: &[String]) {
        let database = match self.database(dir).await {
            Ok(database) => database,
            Err(_) => return,
        };
        for task_id in vanished {
            if let Err(error) = store::mark_task_vanished(&database, task_id).await {
                tracing::warn!(target: TARGET, task_id, error = %error, "failed to mark runs of a vanished task");
            }
        }
        for task_id in appeared {
            if let Err(error) = store::unmark_task_deleted(&database, task_id).await {
                tracing::warn!(target: TARGET, task_id, error = %error, "failed to unmark runs of a task that came back");
            }
        }
    }

    /// 每两秒：任务文件夹的修改时间和大小变了的服务器，重新读文件（软件外面改了也生效）。
    async fn check_files(&self) {
        let servers = self.runtime.lock().await.servers.clone();
        for (server_id, dir) in servers {
            let fingerprint = task_store::fingerprint(&dir).await;
            let same = self.runtime.lock().await.fingerprints.get(&server_id) == Some(&fingerprint);
            if same {
                continue;
            }
            // 读到变化时由 `sync_server` 通知
            if let Err(error) = self.sync_server(&server_id, &dir).await {
                tracing::warn!(target: TARGET, server_id, error = %error, "failed to reload changed task files");
            }
        }
    }

    /// 数据库里记的各任务上次看到的启用状态和总执行次数；没有数据库时为空，读不出来时为 `None`。
    async fn seen_limits(&self, dir: &Path) -> Option<HashMap<String, store::SeenLimits>> {
        if !instance_database_exists(dir) {
            return Some(HashMap::new());
        }
        let found = match self.database(dir).await {
            Ok(database) => store::seen_limits(&database).await.map_err(storage_error),
            Err(error) => Err(error),
        };
        found
            .inspect_err(|error| {
                tracing::warn!(target: TARGET, dir = %dir.display(), error = %error, "failed to read the run limits");
            })
            .ok()
    }

    /// 还没读进内存的（`fresh`）定时任务的处理进度（检查到的时间点、还在排队的计划时间）。
    /// 返回读到的，和读不出来的任务（不是「没记过」）。
    async fn saved_checkpoints(
        &self,
        dir: &Path,
        good: &[(AutomationTaskEntry, SlotFile)],
        fresh: &[String],
    ) -> (HashMap<String, store::SavedProgress>, HashSet<String>) {
        let wanted: Vec<&String> = fresh
            .iter()
            .filter(|id| {
                good.iter().any(|(entry, _)| {
                    &entry.id == *id && matches!(entry.trigger, AutomationTrigger::Schedule { .. })
                })
            })
            .collect();
        let mut checked = HashMap::new();
        let mut unreadable = HashSet::new();
        // 没有数据库文件说明从没记过
        if wanted.is_empty() || !instance_database_exists(dir) {
            return (checked, unreadable);
        }
        let database = match open_instance_database(dir).await {
            Ok(database) => database,
            Err(error) => {
                tracing::warn!(target: TARGET, dir = %dir.display(), error = %error, "failed to read schedule checkpoints");
                unreadable.extend(wanted.into_iter().cloned());
                return (checked, unreadable);
            }
        };
        for id in wanted {
            match store::saved_progress(&database, id).await {
                Ok(Some(saved)) => {
                    checked.insert(id.clone(), saved);
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(target: TARGET, task_id = id, error = %error, "failed to read schedule checkpoint");
                    unreadable.insert(id.clone());
                }
            }
        }
        (checked, unreadable)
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
            if servers.iter().any(|(id, _)| id == &key.server_id) {
                return true;
            }
            // 服务器删了或不再受信任：正在执行的那次跑完，排队的移出，不再触发
            if slot.is_busy() {
                slot.stop_triggers();
                return true;
            }
            false
        });
        runtime
            .problems
            .retain(|server_id, _| servers.iter().any(|(id, _)| id == server_id));
        runtime
            .fingerprints
            .retain(|server_id, _| servers.iter().any(|(id, _)| id == server_id));
        runtime.servers = servers.to_vec();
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
        let (server_id, dir, entry, next_due, running, revision, can_enqueue) = {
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
                slot.file.revision.clone(),
                slot.can_enqueue(),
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
        let schedule = match &draft.trigger {
            AutomationTrigger::Schedule { cron_expression } => {
                Schedule::parse(cron_expression).ok()
            }
            AutomationTrigger::Event(_) => None,
        };
        let once_passed = schedule
            .as_ref()
            .is_some_and(|schedule| schedule.once_passed(Utc::now()));
        let is_once = schedule.as_ref().is_some_and(Schedule::is_once);
        Ok(AutomationTask {
            id: entry.id.clone(),
            draft,
            next_run_at: next_due,
            last_run,
            skipped_unseen: counters.skipped_unseen,
            run_count: counters.run_count,
            running,
            once_passed,
            is_once,
            can_enqueue,
            revision,
            time_zone: local_time_zone(),
        })
    }

    /// 改一个任务的文件：从磁盘读现在的内容，改完写回（任务名变了文件跟着改名）。
    /// 调用方拿着 `sync_lock`。`expected` 是打开编辑时的版本号，文件在那之后被外面改过、
    /// 改坏或删掉时返回 `FileChanged`，不覆盖。返回改之前的定义、改之后的定义和新的文件信息；
    /// 内存里的定义由调用方更新。
    async fn rewrite_task(
        &self,
        key: &TaskKey,
        expected: Option<&str>,
        change: impl FnOnce(&mut AutomationTaskEntry),
    ) -> Result<(AutomationTaskEntry, AutomationTaskEntry, SlotFile), AutomationServiceError> {
        let (dir, path) = {
            let runtime = self.runtime.lock().await;
            let slot = runtime
                .tasks
                .get(key)
                .ok_or(AutomationServiceError::TaskNotFound)?;
            (slot.dir.clone(), slot.file.path.clone())
        };
        let on_disk = task_store::read_file(path.clone())
            .await
            .map_err(|_| AutomationServiceError::FileChanged)?;
        if expected.is_some_and(|revision| revision != on_disk.revision) {
            return Err(AutomationServiceError::FileChanged);
        }
        let created = on_disk.created();
        let document = on_disk
            .parsed
            .map_err(|_| AutomationServiceError::FileChanged)?;
        if document.entry.id != key.task_id {
            return Err(AutomationServiceError::FileChanged);
        }
        let old = document.entry;
        let mut entry = old.clone();
        change(&mut entry);
        let (path, revision) = task_store::save(&dir, Some(&path), &entry, created)
            .await
            .map_err(save_error)?;
        Ok((old, entry, SlotFile { path, revision, created }))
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
                if ticks.is_multiple_of(RELOAD_EVERY_TICKS) {
                    if let Err(error) = service.reload_all().await {
                        tracing::warn!(target: TARGET, error = %error, "failed to reload automation tasks");
                    }
                } else if ticks.is_multiple_of(FILE_CHECK_EVERY_TICKS) {
                    service.check_files().await;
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
        // 匹配在这里做，触发（要读写数据库、文件）交给另一个任务按顺序做：
        // 这里不被慢的数据库拖住，日志广播就不容易积压丢行
        let (triggers, mut pending) =
            tokio::sync::mpsc::unbounded_channel::<(TaskKey, RunTrigger)>();
        let worker = self.me.upgrade().map(|service| {
            tokio::spawn(async move {
                while let Some((key, trigger)) = pending.recv().await {
                    if let Err(error) = service.trigger(&key, trigger, TriggerMode::Auto, None).await {
                        tracing::warn!(target: TARGET, server_id = key.server_id, task_id = key.task_id, error = %error, "event trigger failed");
                    }
                }
            })
        });
        loop {
            let triggered = tokio::select! {
                _ = shutdown.changed() => break,
                event = logs.recv() => match event {
                    Ok(event) if event.line.source == "server" => {
                        // 启动完成：每次启动只认现在这个进程的第一次（之后再出现的、
                        // 重启时旧进程晚到的都不管，聊天伪造不了）
                        let mut found = Vec::new();
                        let (format, bungee) = self.ready_rules(&event.instance_id).await;
                        if let Some(variables) =
                            ready_line(&event.line.line, format.as_deref(), bungee)
                        {
                            let seconds = variables.get("seconds").cloned().unwrap_or_default();
                            if self.note_ready(&event.instance_id, event.run, seconds).await {
                                found = self.ready_matches(&event.instance_id, variables).await;
                            }
                        }
                        found.extend(self.log_matches(&event).await);
                        found
                    }
                    Ok(_) => continue,
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(target: TARGET, skipped, "automation missed log lines; some events may not trigger");
                        continue;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                },
                event = lifecycle.recv() => match event {
                    Ok(event) => {
                        let started = event.kind == ServerLifecycleKind::Started;
                        self.note_lifecycle(&event.instance_id, event.run, started);
                        self.lifecycle_matches(&event).await
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(target: TARGET, skipped, "automation missed server state changes");
                        continue;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                },
            };
            for item in triggered {
                let _ = triggers.send(item);
            }
        }
        drop(triggers);
        if let Some(worker) = worker {
            let _ = worker.await;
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
                key.server_id == event.instance_id && slot.entry.enabled && slot.accepts_triggers()
            })
            .filter_map(|(key, slot)| {
                // 进程状态的事件看生命周期；启动完成另外认（见 `ready_matches`）
                let matcher = slot.matcher.as_ref().filter(|matcher| {
                    !matcher.is_state_event() && matcher.event() != AutomationEventKind::ServerReady
                })?;
                let line = parsed
                    .get_or_insert_with(|| ParsedLine::new(&event.line.line, format.as_deref()));
                let variables = matcher.match_line(line)?;
                Some((key.clone(), engine::event_trigger(matcher.event(), variables)))
            })
            .collect()
    }

    /// 这次启动第一次出现启动完成时，等这个事件的任务（判断见 `event::ready_line`）。
    async fn ready_matches(
        &self,
        server_id: &str,
        variables: EventVariables,
    ) -> Vec<(TaskKey, RunTrigger)> {
        let runtime = self.runtime.lock().await;
        runtime
            .tasks
            .iter()
            .filter(|(key, slot)| {
                key.server_id == server_id && slot.entry.enabled && slot.accepts_triggers()
            })
            .filter(|(_, slot)| {
                slot.matcher
                    .as_ref()
                    .is_some_and(|matcher| matcher.event() == AutomationEventKind::ServerReady)
            })
            .map(|(key, _)| {
                let trigger =
                    engine::event_trigger(AutomationEventKind::ServerReady, variables.clone());
                (key.clone(), trigger)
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
                key.server_id == event.instance_id && slot.entry.enabled && slot.accepts_triggers()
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
        // 先标中断再读入任务：读入之后就可能开始新的执行（读入时第一次见到的服务器也会标，
        // 只标这次启动之前开始的，所以重复标不要紧）
        for (server_id, dir) in &servers {
            // 没有数据库文件说明从没记过，不为此创建文件
            if instance_database_exists(dir) {
                self.interrupt_stale_runs(server_id, dir).await;
            }
        }
        self.load_servers(&servers).await;
    }

    /// 处理到期的定时任务：晚不到一分钟的照常触发，更晚的补跑或记为错过（见 [`due`]）。
    /// 处理完记下检查到的时间点。
    ///
    /// 只有准点的（晚不到一分钟，最多几十个时间点）在锁里直接算；有错过的可能要推很多个
    /// 时间点，锁里只取好要用的、标上「推算中」，放到后台线程推算，推完再拿锁对一下定义
    /// 没变才用（见 [`Self::finish_due`]）。推算期间别的任务、页面、事件都不用等。
    async fn fire_due(&self, now: DateTime<Utc>) {
        // 重设过的检查到的时间点先写下，写下之前这个任务不开始新的一段（见 `Slot::reset_pending`）
        self.write_resets(None).await;
        let mut work = Vec::new();
        let mut jobs = Vec::new();
        {
            let mut runtime = self.runtime.lock().await;
            for (key, slot) in runtime.tasks.iter_mut() {
                if !slot.accepts_triggers() || slot.computing.is_some() || slot.reset_pending {
                    continue;
                }
                // 停用了的不处理；因次数用完停用的还要处理已经占了名额的（`carried`）
                if !slot.entry.enabled && !(slot.quota_stopped && !slot.carried.is_empty()) {
                    continue;
                }
                // 正在恢复备份：到期的先不处理，恢复完了按错过、补跑的规则接着算
                if self.is_restoring(&key.server_id) {
                    continue;
                }
                let Some(schedule) = &slot.schedule else {
                    continue;
                };
                // 系统时钟往回调了：下一次比「从现在算的下一次」还晚，按现在重新算，
                // 不用一直等到原来算好的时间
                if let Some(first) = slot.next_due
                    && let Some(expected) = schedule.next_after(now)
                    && first > expected
                {
                    slot.next_due = Some(expected);
                    slot.checked_until = now;
                    slot.reset_pending = true;
                    slot.carried.clear();
                    continue;
                }
                // 到期的第一个；上次退出时还在排队的（`carried`）也要处理，即使现在没有到期的
                let first = slot.next_due.filter(|first| *first <= now);
                if first.is_none() && slot.carried.is_empty() {
                    continue;
                }
                let settings = &slot.entry.settings;
                let catch_up = if settings.catch_up {
                    settings.catch_up_limit
                } else {
                    0
                };
                let previous = (slot.next_due, slot.checked_until);
                if first.is_none_or(|first| now - first < due::MISSED_AFTER) {
                    // 都是准点的：没几个，直接算
                    let mut times = match first {
                        Some(first) => match due::collect(
                            schedule,
                            first,
                            now,
                            catch_up,
                            &AtomicBool::new(false),
                        ) {
                            Some(times) => times,
                            None => continue,
                        },
                        None => due::DueTimes { until: now, ..due::DueTimes::default() },
                    };
                    let carried = std::mem::take(&mut slot.carried);
                    due::merge_carried(&mut times, &carried, catch_up, now);
                    // 处理进度等这一段处理完了再写（见 [`Self::handle_due`]）
                    if slot.entry.enabled {
                        slot.next_due = schedule.next_after(times.until);
                    }
                    slot.checked_until = times.until;
                    work.push(DueWork {
                        key: key.clone(),
                        task_name: slot.entry.name.clone(),
                        dir: slot.dir.clone(),
                        keep_runs: settings.keep_runs,
                        times,
                        version: slot.schedule_version,
                        previous,
                        carried,
                    });
                    continue;
                }
                let Some(first) = first else {
                    continue;
                };
                let abort = Arc::new(AtomicBool::new(false));
                slot.computing = Some(abort.clone());
                jobs.push(DueJob {
                    key: key.clone(),
                    schedule: schedule.clone(),
                    first,
                    now,
                    catch_up,
                    version: slot.schedule_version,
                    abort,
                });
            }
        }
        for job in jobs {
            let Some(service) = self.me.upgrade() else {
                break;
            };
            tokio::spawn(async move { service.compute_due(job).await });
        }
        for item in work {
            self.handle_due(item).await;
        }
    }

    /// 在后台线程推算一段错过的时间点，推完交给 [`Self::finish_due`]。
    async fn compute_due(&self, job: DueJob) {
        let DueJob {
            key,
            schedule,
            first,
            now,
            catch_up,
            version,
            abort,
        } = job;
        let flag = abort.clone();
        let times = tokio::task::spawn_blocking(move || {
            due::collect(&schedule, first, now, catch_up, &flag)
                .map(|times| (schedule, times, catch_up))
        })
        .await
        .ok()
        .flatten();
        self.finish_due(&key, version, &abort, times).await;
    }

    /// 后台推算回来：任务还在、定义没变（版本号对得上）才用，然后照常补跑、记错过、触发；
    /// 变过的不用，下一秒按新的定义重新算。处理完才去掉「推算中」，这期间调度不再碰这个任务。
    async fn finish_due(
        &self,
        key: &TaskKey,
        version: u64,
        abort: &Arc<AtomicBool>,
        computed: Option<(Schedule, due::DueTimes, u32)>,
    ) {
        let work = {
            let mut runtime = self.runtime.lock().await;
            let Some(slot) = runtime.tasks.get_mut(key) else {
                return;
            };
            let usable = slot.schedule_version == version
                && slot.entry.enabled
                && !slot.reset_pending
                && slot.accepts_triggers()
                && !abort.load(Ordering::Relaxed)
                && !self.is_restoring(&key.server_id);
            match computed.filter(|_| usable) {
                Some((schedule, mut times, catch_up)) => {
                    let previous = (slot.next_due, slot.checked_until);
                    let carried = std::mem::take(&mut slot.carried);
                    let until = times.until;
                    due::merge_carried(&mut times, &carried, catch_up, until);
                    slot.next_due = schedule.next_after(times.until);
                    slot.checked_until = times.until;
                    Some(DueWork {
                        key: key.clone(),
                        task_name: slot.entry.name.clone(),
                        dir: slot.dir.clone(),
                        keep_runs: slot.entry.settings.keep_runs,
                        times,
                        version,
                        previous,
                        carried,
                    })
                }
                None => None,
            }
        };
        if let Some(work) = work {
            self.handle_due(work).await;
        }
        // 只清自己标的「推算中」：中途被停下、又标了新一轮的，不动别人的
        if let Some(slot) = self.runtime.lock().await.tasks.get_mut(key)
            && slot
                .computing
                .as_ref()
                .is_some_and(|mine| Arc::ptr_eq(mine, abort))
        {
            slot.computing = None;
        }
    }

    /// 处理一段到期的时间点：补跑、照常触发，再把错过的记录和这个任务的处理进度一起写下。
    ///
    /// 每个计划时间开始执行、记成未执行、进了队列、被用户移出时都在数据库里记下
    /// （[`store::PlannedState`]），和可以裁掉的执行记录分开。软件在处理到一半时退出，下次从
    /// 上次写下的进度重新算这一段：处理过的不再执行、不再记成错过，开始了没执行完的恢复时
    /// 记成中断，不自动重来；还没开始的照常补跑或触发。进度写下后，还在排队的仍记着「待开始」，
    /// 退出后重新启动时按补跑、错过的规则重算（[`Slot::carried`]）。
    ///
    /// 进度只越过确认处理完的：这一段有任何一处没做成（这台服务器正在恢复备份、读不出处理过
    /// 哪些、触发时写不进数据库、进度写不下），整段的进度退回去，下一秒重新算。重新算时，数据库
    /// 里处理过的、内存里正在排队和执行的都不再触发。
    async fn handle_due(&self, work: DueWork) {
        let DueWork {
            key,
            task_name,
            dir,
            keep_runs,
            times,
            version,
            previous,
            carried,
        } = work;
        let task_id = key.task_id.as_str();
        let retry = |carried: Vec<DateTime<Utc>>| {
            self.keep_due(&key, version, times.until, previous, carried)
        };
        // 正在恢复备份（或者恢复在等着开始）：不等它，不然别的服务器的调度都跟着等。
        // 恢复完再按错过、补跑的规则算
        let Ok(_gate) = self.restore_gate(&key.server_id).try_read_owned() else {
            retry(carried).await;
            return;
        };
        let first = [
            times.missed.first(),
            times.missed_over.map(|range| range.first),
            times.catch_up.first().copied(),
            times.on_time.first().copied(),
        ]
        .into_iter()
        .flatten()
        .min();
        let database = match self.database(&dir).await {
            Ok(database) => database,
            Err(error) => {
                tracing::warn!(target: TARGET, task_id, error = %error, "failed to open the database for due times; will retry");
                retry(carried).await;
                return;
            }
        };
        let mut done = match first {
            Some(first) => match store::planned_done(&database, task_id, first).await {
                Ok(done) => done,
                // 不知道哪些处理过：不能当成都没处理过（会重复执行），等下一次再算
                Err(error) => {
                    tracing::warn!(target: TARGET, task_id, error = %error, "failed to read handled schedule times; will retry");
                    retry(carried).await;
                    return;
                }
            },
            None => HashSet::new(),
        };
        if let Some(slot) = self.runtime.lock().await.tasks.get(&key) {
            done.extend(slot.planned_in_memory());
        }
        let mut missed = if done.is_empty() {
            times.missed
        } else {
            times.missed.without(&done)
        };
        let mut over = times.missed_over;
        let catch_up = times
            .catch_up
            .into_iter()
            .map(|at| (at, TriggerMode::CatchUp));
        let on_time = times.on_time.into_iter().map(|at| (at, TriggerMode::Auto));
        for (at, mode) in catch_up.chain(on_time).filter(|(at, _)| !done.contains(at)) {
            let trigger = match mode {
                TriggerMode::CatchUp => engine::catch_up_trigger(at),
                _ => engine::planned_trigger(at),
            };
            match self.trigger(&key, trigger, mode, Some(version)).await {
                // 补跑；任务这期间被停用了（比如总执行次数用完）的，补不了就记为错过
                Ok(engine::Accepted::Ignored) if mode == TriggerMode::CatchUp => {
                    match over.as_mut() {
                        Some(range) => range.last = range.last.max(at),
                        None => missed.push(at),
                    }
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(target: TARGET, task_id, error = %error, "scheduled trigger failed; will retry");
                    retry(carried).await;
                    return;
                }
            }
        }
        let missed_run = self.missed_run(&key, &task_name, missed, over).await;
        // 错过的照样记（哪怕这期间因次数用完停用了）；进度按现在的定义写，定时定义变了、
        // 重设过就不动（已经按新定义重设过）。上次在排队、这次处理完了（开始了、记成错过或
        // 未执行、被忽略）的不再是「待开始」，还在队列里的留着。已经删了（或正在删）的什么都不写
        // `write` 为空：不写库。不为空时，`advance_to` 是检查到的时间点推进到哪（为空时进度不动，
        // 只记错过），`resolved` 是处理完、不再是「待开始」的
        let write = {
            let runtime = self.runtime.lock().await;
            match runtime.tasks.get(&key) {
                Some(slot) if !slot.deleting => {
                    let current = slot.schedule_version == version && !slot.reset_pending;
                    let advance_to = slot
                        .progress_point()
                        .filter(|_| current)
                        .map(|_| times.until);
                    let queued: HashSet<DateTime<Utc>> = slot.planned_in_memory().collect();
                    let resolved = carried
                        .iter()
                        .copied()
                        .filter(|at| !queued.contains(at))
                        .collect::<Vec<_>>();
                    Some((advance_to, resolved))
                }
                _ => None,
            }
        };
        if let Some((advance_to, resolved)) = write {
            let written =
                store::finish_due(&database, task_id, missed_run.as_ref(), advance_to, &resolved)
                    .await;
            match written {
                Ok(()) => {
                    if missed_run.is_some()
                        && let Some(keep) = keep_runs
                        && let Err(error) = store::trim_runs(&database, task_id, keep).await
                    {
                        tracing::warn!(target: TARGET, task_id, error = %error, "failed to trim runs");
                    }
                }
                Err(error) => {
                    tracing::warn!(target: TARGET, task_id, error = %error, "failed to record missed runs and the schedule checkpoint; will retry");
                    retry(carried).await;
                    return;
                }
            }
        }
        self.changed(&key.server_id, task_id);
    }

    /// 这一段到期时间没能处理完：内存里的进度退回去（任务定义、进度都没变过时），之后重新算。
    async fn keep_due(
        &self,
        key: &TaskKey,
        version: u64,
        until: DateTime<Utc>,
        previous: (Option<DateTime<Utc>>, DateTime<Utc>),
        carried: Vec<DateTime<Utc>>,
    ) {
        let mut runtime = self.runtime.lock().await;
        if let Some(slot) = runtime.tasks.get_mut(key)
            && slot.schedule_version == version
            && !slot.reset_pending
            && slot.checked_until == until
        {
            (slot.next_due, slot.checked_until) = previous;
            let mut all = carried;
            all.append(&mut slot.carried);
            all.sort();
            all.dedup();
            slot.carried = all;
        }
    }

    /// 一段错过合成的一条记录（错过不发提醒）；没有错过、任务已经删了（或正在删）时为空。
    /// 错过太多（`over`）时不逐个列出，只记头尾。
    async fn missed_run(
        &self,
        key: &TaskKey,
        task_name: &str,
        missed: MissedTimes,
        over: Option<due::MissedRange>,
    ) -> Option<AutomationRun> {
        let (first, last) = match over {
            Some(range) => (range.first, range.last),
            None => (missed.first()?, missed.last()?),
        };
        let alive = self
            .runtime
            .lock()
            .await
            .tasks
            .get(key)
            .is_some_and(|slot| !slot.deleting);
        if !alive {
            return None;
        }
        let mut run =
            engine::new_run(&key.task_id, task_name, engine::schedule_trigger(), first, false);
        run.status = RunStatus::Missed;
        run.finished_at = Some(last);
        if over.is_some() {
            run.missed_over = Some(due::MISSED_MAX);
        } else {
            run.missed = missed.into_segments();
        }
        Some(run)
    }

    /// 把重设过的检查到的时间点写进数据库（`server_id` 为空时所有服务器的）。检查到的时间点只有
    /// 两处写：这里（重设）和处理完一段到期时间时（[`store::finish_due`]）；重设写下之前这个任务
    /// 不开始新的一段，两处按先后写，不会互相盖掉。写不下的留着，下一秒再写。
    async fn write_resets(&self, server_id: Option<&str>) {
        let _one_at_a_time = self.reset_lock.lock().await;
        // 任务、目录、要记的检查到的时间点、还在队列里的计划时间
        type Reset = (TaskKey, PathBuf, Option<DateTime<Utc>>, Vec<DateTime<Utc>>);
        let resets: Vec<Reset> = {
            let mut runtime = self.runtime.lock().await;
            runtime
                .tasks
                .iter_mut()
                .filter(|(key, slot)| {
                    slot.reset_pending && server_id.is_none_or(|id| key.server_id == id)
                })
                .map(|(key, slot)| {
                    slot.reset_pending = false;
                    let queued = slot.planned_in_memory().collect();
                    (key.clone(), slot.dir.clone(), slot.progress_point(), queued)
                })
                .collect()
        };
        for (key, dir, at, queued) in resets {
            let task_id = key.task_id.as_str();
            let result = match self.database(&dir).await {
                Ok(database) => store::reset_progress(&database, task_id, at, &queued)
                    .await
                    .map_err(storage_error),
                Err(error) => Err(error),
            };
            if let Err(error) = result {
                tracing::warn!(target: TARGET, task_id, error = %error, "failed to save schedule checkpoint; will retry");
                if let Some(slot) = self.runtime.lock().await.tasks.get_mut(&key) {
                    slot.reset_pending = true;
                }
            }
        }
    }
}

/// 现在的本地时间（写进文件的 `created`，到秒）。
fn now_local() -> DateTime<FixedOffset> {
    let now = Local::now().fixed_offset();
    now - chrono::Duration::nanoseconds(i64::from(now.timestamp_subsec_nanos()))
}

/// 读到的一台服务器的任务文件：能运行的、有问题的，以及所有文件里出现过的任务 id
/// （包括坏文件里尽量找出的，用来区分「文件写坏了」和「文件没了」）。
struct LoadedFiles {
    good: Vec<(AutomationTaskEntry, SlotFile)>,
    problems: Vec<AutomationFileProblem>,
    known_ids: HashSet<String>,
}

/// 删除时暂放、没能放回原处的任务文件（原处已经有了别的文件）：留在暂放的地方，列成文件问题，
/// 写明在哪，由用户决定留哪份。
fn left_over_problem(path: PathBuf) -> AutomationFileProblem {
    AutomationFileProblem {
        file: path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        task_id: None,
        task_name: None,
        line: None,
        column: None,
        step: None,
        message: RunMessage::new("file_left_after_delete").with("path", path.display().to_string()),
    }
}

/// 检查读到的文件：读不出来的、两个文件 id 重复的（两个都不运行）、内容检查不通过的都算有问题。
fn load_files(server_id: &str, files: Vec<TaskFile>, now: DateTime<Utc>) -> LoadedFiles {
    let mut owners: HashMap<String, Vec<String>> = HashMap::new();
    for file in &files {
        if let Some(id) = file.id() {
            owners
                .entry(id.to_owned())
                .or_default()
                .push(file.file_name());
        }
    }
    let known_ids = owners.keys().cloned().collect();
    let mut good = Vec::new();
    let mut problems = Vec::new();
    for file in files {
        let name = file.file_name();
        let problem = |task_id: Option<String>,
                       task_name: Option<String>,
                       step: Option<u32>,
                       problem: FileProblem| {
            AutomationFileProblem {
                file: name.clone(),
                task_id,
                task_name,
                line: problem.line,
                column: problem.column,
                step,
                message: problem.message,
            }
        };
        let document = match &file.parsed {
            Ok(document) => document,
            Err(error) => {
                problems.push(problem(
                    file.fallback_id.clone(),
                    file.fallback_name.clone(),
                    None,
                    error.clone(),
                ));
                continue;
            }
        };
        let id = document.entry.id.clone();
        let name_of_task = Some(document.entry.name.clone());
        let others: Vec<&String> = owners
            .get(&id)
            .map(|owners| owners.iter().filter(|owner| **owner != name).collect())
            .unwrap_or_default();
        if !others.is_empty() {
            let others: Vec<&str> = others.iter().map(|other| other.as_str()).collect();
            problems.push(problem(
                Some(id.clone()),
                name_of_task,
                None,
                FileProblem {
                    line: None,
                    column: None,
                    message: RunMessage::new("file_duplicate_id")
                        .with("id", &id)
                        .with("files", others.join(", ")),
                },
            ));
            continue;
        }
        // 和软件里保存时同样的检查；单次任务时间已过不算文件有误（只是不会再执行），
        // 「保存后的文件会太大」也不算（原文没超过上限，读得出来就能用）
        let mut draft = document.entry.to_draft(server_id);
        let _ = normalize_draft(&mut draft, now);
        let issue = check_draft(&draft, now)
            .into_iter()
            .find(|issue| ![ONCE_PASSED, TASK_TOO_LARGE].contains(&issue.message.code.as_str()));
        if let Some(issue) = issue {
            let step = issue
                .action_id
                .as_deref()
                .and_then(|action_id| step_number(&draft.actions, action_id));
            // 读成任务以后没有位置了：再扫一遍原文，找出这一步在第几行
            let position = step.zip(file.source.as_deref()).and_then(|(step, text)| {
                sealantern_feature::server::automation::task_file::step_position(text, step)
            });
            problems.push(problem(
                Some(id.clone()),
                name_of_task,
                step,
                FileProblem {
                    line: position.map(|(line, _)| line),
                    column: position.map(|(_, column)| column),
                    message: issue.message,
                },
            ));
            continue;
        }
        let created = file.created();
        good.push((
            AutomationTaskEntry::from_draft(id, draft),
            SlotFile {
                path: file.path,
                revision: file.revision,
                created,
            },
        ));
    }
    LoadedFiles { good, problems, known_ids }
}

/// 步骤在编辑页和执行记录里的编号：从上往下连续数，分支里的也接着数。
fn step_number(actions: &[AutomationAction], id: &str) -> Option<u32> {
    fn walk(actions: &[AutomationAction], id: &str, next: &mut u32) -> Option<u32> {
        for action in actions {
            let number = *next;
            *next += 1;
            if action.id() == id {
                return Some(number);
            }
            for branch in action.branches().into_iter().flatten() {
                if let Some(found) = walk(branch, id, next) {
                    return Some(found);
                }
            }
        }
        None
    }
    walk(actions, id, &mut 1)
}

/// 放到后台推算的一段到期时间点（见 [`CoreAutomationService::fire_due`]）。
struct DueJob {
    key: TaskKey,
    schedule: Schedule,
    first: DateTime<Utc>,
    now: DateTime<Utc>,
    catch_up: u32,
    /// 发起时任务的定时定义版本（[`Slot::schedule_version`]）。
    version: u64,
    abort: Arc<AtomicBool>,
}

/// 一个任务这次要处理的到期时间点。
struct DueWork {
    key: TaskKey,
    task_name: String,
    dir: PathBuf,
    keep_runs: Option<u32>,
    times: due::DueTimes,
    /// 算这一段时任务的定时定义版本（[`Slot::schedule_version`]）。
    version: u64,
    /// 算这一段之前的下一次时间和检查到的时间点：处理不了时退回去（[`CoreAutomationService::keep_due`]）。
    previous: (Option<DateTime<Utc>>, DateTime<Utc>),
    /// 这一段里并进来的、上次退出时还在排队的计划时间（[`Slot::carried`]）。
    carried: Vec<DateTime<Utc>>,
}

#[async_trait]
impl<H: AutomationHost> AutomationService for CoreAutomationService<H> {
    async fn list(&self, server_id: &str) -> Result<Vec<AutomationTask>, AutomationServiceError> {
        let dir = self.server_dir(server_id).await?;
        self.sync_server(server_id, &dir).await?;
        // 按创建时间排（一样时按文件名）；写坏了、只是在等正在执行的那次跑完的不列
        let keys: Vec<TaskKey> = {
            let runtime = self.runtime.lock().await;
            let mut tasks: Vec<(&TaskKey, &Slot)> = runtime
                .tasks
                .iter()
                .filter(|(key, slot)| key.server_id == server_id && !slot.broken)
                .collect();
            tasks.sort_by(|(_, a), (_, b)| {
                (a.file.created, &a.file.path).cmp(&(b.file.created, &b.file.path))
            });
            tasks.into_iter().map(|(key, _)| key.clone()).collect()
        };
        let mut tasks = Vec::with_capacity(keys.len());
        for key in keys {
            tasks.push(self.task_view(&key).await?);
        }
        Ok(tasks)
    }

    async fn file_problems(
        &self,
        server_id: &str,
    ) -> Result<Vec<AutomationFileProblem>, AutomationServiceError> {
        let dir = self.server_dir(server_id).await?;
        self.sync_server(server_id, &dir).await?;
        let mut problems = self
            .runtime
            .lock()
            .await
            .problems
            .get(server_id)
            .cloned()
            .unwrap_or_default();
        if let Err(problem) = task_store::read_settings(&dir)
            .await
            .map_err(storage_error)?
        {
            problems.push(AutomationFileProblem {
                file: "settings.yaml".into(),
                task_id: None,
                task_name: None,
                line: problem.line,
                column: problem.column,
                step: None,
                message: problem.message,
            });
        }
        Ok(problems)
    }

    async fn get(
        &self,
        server_id: &str,
        task_id: &str,
    ) -> Result<Option<AutomationTask>, AutomationServiceError> {
        // 先读一遍文件：编辑页按这里的内容和版本号编辑，软件外面刚改过的也要拿到
        let dir = match self.server_dir(server_id).await {
            Ok(dir) => dir,
            Err(AutomationServiceError::ServerNotFound) => return Ok(None),
            Err(error) => return Err(error),
        };
        self.sync_server(server_id, &dir).await?;
        let key = TaskKey::new(server_id, task_id);
        let (exists, broken_file) = {
            let runtime = self.runtime.lock().await;
            let exists = runtime.tasks.get(&key).is_some_and(|slot| !slot.broken);
            // 任务还在，只是文件有误（列表里是一张「文件有误」卡片）：说清楚，不说「不存在」
            let broken_file = runtime.problems.get(server_id).is_some_and(|problems| {
                problems
                    .iter()
                    .any(|problem| problem.task_id.as_deref() == Some(task_id))
            });
            (exists, broken_file)
        };
        if exists {
            self.task_view(&key).await.map(Some)
        } else if broken_file {
            Err(AutomationServiceError::FileInvalid)
        } else {
            Ok(None)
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
        let mut entry = AutomationTaskEntry::from_draft(id.clone(), draft.clone());
        // 内存里的步骤 id 和读文件时生成的一样，之后重读不会当成改了
        renumber_ids(&mut entry.actions);
        let created = now_local();
        let key = TaskKey::new(draft.server_id.clone(), id);
        {
            let _sync = self.sync_lock.lock().await;
            // 正在恢复备份：任务文件所在的目录马上要被换掉，现在改的会丢
            if self.is_restoring(&draft.server_id) {
                return Err(AutomationServiceError::ServerRestoring);
            }
            let (path, revision) = task_store::save(&dir, None, &entry, created)
                .await
                .map_err(save_error)?;
            let file = SlotFile { path, revision, created };
            self.runtime
                .lock()
                .await
                .tasks
                .insert(key.clone(), Slot::new(dir, file, entry, now, None));
        }
        self.write_resets(Some(&key.server_id)).await;
        self.task_view(&key).await
    }

    async fn update(
        &self,
        server_id: &str,
        task_id: &str,
        mut draft: AutomationTaskDraft,
        revision: Option<&str>,
    ) -> Result<AutomationTask, AutomationServiceError> {
        let now = Utc::now();
        if draft.server_id != server_id {
            // 任务不能换到别的服务器
            return Err(AutomationServiceError::InvalidInput);
        }
        let key = TaskKey::new(server_id, task_id);
        let dir = self.locate(&key).await?;
        normalize_draft(&mut draft, now).map_err(draft_error)?;
        let mut written = AutomationTaskEntry::from_draft(task_id.to_owned(), draft);
        renumber_ids(&mut written.actions);

        let (recorded, renamed, entry) = {
            let _sync = self.sync_lock.lock().await;
            // 正在恢复备份：任务文件所在的目录马上要被换掉，现在改的会丢
            if self.is_restoring(server_id) {
                return Err(AutomationServiceError::ServerRestoring);
            }
            // 和文件里原来那条比，不和内存里的比：内存可能还没读到外面的修改
            let (old, entry, file) = self
                .rewrite_task(&key, revision, |entry| *entry = written)
                .await?;
            // 修改了总执行次数，或在编辑页重新启用，都重新计数：拿着这个任务的计数顺序锁，
            // 先清数据库，再在内存里清零（见 `RunCounter`）
            let recount = seen_of(&old).recount_for(seen_of(&entry));
            let counter = self.run_counter(&key);
            let _serial = if recount {
                Some(counter.serial.clone().lock_owned().await)
            } else {
                None
            };
            let recorded = match self.database(&dir).await {
                Ok(database) => store::record_seen(&database, task_id, seen_of(&entry), recount)
                    .await
                    .map_err(storage_error),
                Err(error) => Err(error),
            };
            let mut runtime = self.runtime.lock().await;
            let slot = runtime
                .tasks
                .get_mut(&key)
                .ok_or(AutomationServiceError::TaskNotFound)?;
            slot.file = file;
            let timing_changed = old.trigger != entry.trigger || old.enabled != entry.enabled;
            if catch_up_changed(&old, &entry) {
                slot.catch_up_changed();
            }
            slot.entry = entry.clone();
            if !entry.enabled {
                slot.drop_queue();
            }
            if timing_changed {
                slot.reschedule(now);
            }
            if recount {
                counter.recounted();
                slot.started = Some(0);
            }
            (recorded, old.name != entry.name, entry)
        };
        self.write_resets(Some(server_id)).await;
        recorded?;
        let database = self.database(&dir).await?;
        if renamed {
            store::rename_task(&database, task_id, &entry.name)
                .await
                .map_err(storage_error)?;
        }
        self.changed(server_id, task_id);
        self.task_view(&key).await
    }

    async fn delete(
        &self,
        server_id: &str,
        task_id: &str,
        revision: Option<&str>,
    ) -> Result<(), AutomationServiceError> {
        let key = TaskKey::new(server_id, task_id);
        let dir = self.locate(&key).await?;
        {
            let _sync = self.sync_lock.lock().await;
            // 正在恢复备份：任务文件所在的目录马上要被换掉，现在改的会丢
            if self.is_restoring(server_id) {
                return Err(AutomationServiceError::ServerRestoring);
            }
            let (path, revision) = {
                let mut runtime = self.runtime.lock().await;
                let slot = runtime
                    .tasks
                    .get_mut(&key)
                    .ok_or(AutomationServiceError::TaskNotFound)?;
                // 确认删除时看到的不是现在的内容（打开确认框之后已经重新读到了外面的修改）：
                // 不删，让页面刷新后重新确认
                if revision.is_some_and(|seen| seen != slot.file.revision) {
                    drop(runtime);
                    self.changed(server_id, "");
                    return Err(AutomationServiceError::FileChanged);
                }
                if slot.is_busy() {
                    return Err(AutomationServiceError::TaskRunning);
                }
                // 删文件时不拿着内存的锁，这期间触发的执行会在删除之后才结束，
                // 保存记录时又把“已删除”标记改回去；所以检查的同时标上，不再接受触发
                slot.deleting = true;
                (slot.file.path.clone(), slot.file.revision.clone())
            };
            // 只删确认时的那个版本（见 `task_store::remove_if_unchanged`）。软件外面刚改过、换过
            // 这个文件（换成了别的任务、改坏了、改了内容），或者文件已经不在这里了（删了、
            // 移走了）：什么都不删，按文件现在的样子重新读一遍，让用户看到再决定
            let removed = task_store::remove_if_unchanged(&dir, &path, &revision).await;
            let mut runtime = self.runtime.lock().await;
            match removed {
                Ok(task_store::Removal::Removed) => {}
                Ok(
                    task_store::Removal::Changed
                    | task_store::Removal::Missing
                    | task_store::Removal::LeftAt(_),
                ) => {
                    if let Some(slot) = runtime.tasks.get_mut(&key) {
                        slot.deleting = false;
                    }
                    drop(runtime);
                    if let Err(error) = self.sync_server_locked(server_id, &dir).await {
                        tracing::warn!(target: TARGET, server_id, error = %error, "failed to reload changed task files");
                    }
                    self.changed(server_id, "");
                    let gone = !self.runtime.lock().await.tasks.contains_key(&key);
                    return Err(if gone {
                        AutomationServiceError::TaskNotFound
                    } else {
                        AutomationServiceError::FileChanged
                    });
                }
                Err(error) => {
                    if let Some(slot) = runtime.tasks.get_mut(&key) {
                        slot.deleting = false;
                    }
                    return Err(storage_error(error));
                }
            }
            runtime.tasks.remove(&key);
            drop(runtime);
            // 计数器也不要了：作废代号，万一还有没写进数据库的 +1 也不再加（不会把删掉的计数
            // 重新建出来）；同一个 id 以后再出现时是新的计数器
            let counter = self.run_counter(&key);
            let _serial = counter.serial.lock().await;
            counter.recounted();
            self.run_counters
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&key);
        }
        // 任务已经删了：记录标不上「已删除」只记日志，不当成删除失败
        if instance_database_exists(&dir) {
            let marked = match self.database(&dir).await {
                Ok(database) => store::mark_task_deleted(&database, task_id)
                    .await
                    .map_err(storage_error),
                Err(error) => Err(error),
            };
            if let Err(error) = marked {
                tracing::warn!(target: TARGET, task_id, error = %error, "task deleted but its runs were not marked");
            }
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
        let recorded = {
            let _sync = self.sync_lock.lock().await;
            // 正在恢复备份：任务文件所在的目录马上要被换掉，现在改的会丢
            if self.is_restoring(server_id) {
                return Err(AutomationServiceError::ServerRestoring);
            }
            {
                let runtime = self.runtime.lock().await;
                let slot = runtime
                    .tasks
                    .get(&key)
                    .ok_or(AutomationServiceError::TaskNotFound)?;
                if enabled
                    && slot
                        .schedule
                        .as_ref()
                        .is_some_and(|schedule| schedule.once_passed(now))
                {
                    return Err(AutomationServiceError::OncePassed);
                }
            }
            let (old, entry, file) = self
                .rewrite_task(&key, None, |entry| entry.enabled = enabled)
                .await?;
            // 重新启用时拿着这个任务的计数顺序锁，先清数据库，再在内存里清零、启用
            // （见 `RunCounter`）
            let recount = seen_of(&old).recount_for(seen_of(&entry));
            let counter = self.run_counter(&key);
            let _serial = if recount {
                Some(counter.serial.clone().lock_owned().await)
            } else {
                None
            };
            let recorded = match self.database(&dir).await {
                Ok(database) => store::record_seen(&database, task_id, seen_of(&entry), recount)
                    .await
                    .map_err(storage_error),
                Err(error) => Err(error),
            };
            let mut runtime = self.runtime.lock().await;
            if let Some(slot) = runtime.tasks.get_mut(&key) {
                slot.file = file;
                slot.entry.enabled = enabled;
                if !enabled {
                    slot.drop_queue();
                }
                if recount {
                    counter.recounted();
                    slot.started = Some(0);
                }
                slot.reschedule(now);
            }
            recorded
        };
        self.write_resets(Some(server_id)).await;
        recorded?;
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
            .trigger(&key, engine::manual_trigger(), TriggerMode::Manual, None)
            .await?;
        Ok(match outcome {
            engine::Accepted::Queued => RunNowOutcome::Queued,
            engine::Accepted::Started => RunNowOutcome::Started,
            // 手动执行不受停用、次数限制，被忽略只可能是没有动作（读文件时会检查）
            engine::Accepted::Skipped | engine::Accepted::Ignored => {
                return Err(AutomationServiceError::InvalidInput);
            }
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
            // 最后一步正处在不能中途停的阶段：取消没有作用，不接受（不然会记成「已取消」，
            // 其实这一步照样做完了）
            if !active.progress.cancellable {
                return Err(AutomationServiceError::NotCancellable);
            }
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
        let dir = self.locate(&key).await?;
        // 移出和开始执行只有一方成功：
        // - 定时计划时间以数据库里的状态为准：先记成「已移出」（永久取消，重新启动后不重算）；
        //   已经记成开始的移不出。记成已移出之后才从队列里拿出来开始的，开始时会被拒绝、不执行
        //   （`store::start_run`）。记不下时不移出，免得以为移出了、重启后又执行；
        // - 手动、事件触发的排队不落库，以内存队列为准：拿锁时还在队列里的才算移出。
        // 已经开始了的报「已经开始」。之后才排进来的不算在这次移出里
        let (chosen, started_before): (Vec<(String, Option<DateTime<Utc>>)>, bool) = {
            let runtime = self.runtime.lock().await;
            match runtime.tasks.get(&key) {
                Some(slot) => (
                    slot.queue
                        .iter()
                        .filter(|run| match &target {
                            DequeueTarget::All => true,
                            DequeueTarget::Runs(ids) => ids.contains(&run.id),
                        })
                        .map(|run| (run.id.clone(), run.trigger.planned_at))
                        .collect(),
                    // 要移出的那次已经在执行了
                    matches!(&target, DequeueTarget::Runs(ids)
                        if slot.active.as_ref().is_some_and(|active| ids.contains(&active.run.id))),
                ),
                None => (Vec::new(), false),
            }
        };
        let planned: Vec<DateTime<Utc>> = chosen.iter().filter_map(|(_, at)| *at).collect();
        let started_planned = if planned.is_empty() {
            Vec::new()
        } else {
            let database = self.database(&dir).await?;
            store::mark_removed(&database, task_id, &planned)
                .await
                .map_err(storage_error)?
        };
        let started_unplanned = {
            let mut runtime = self.runtime.lock().await;
            match runtime.tasks.get_mut(&key) {
                Some(slot) => {
                    let mut started = false;
                    for (id, at) in &chosen {
                        let before = slot.queue.len();
                        slot.queue.retain(|run| &run.id != id);
                        started |= at.is_none()
                            && slot.queue.len() == before
                            && slot
                                .active
                                .as_ref()
                                .is_some_and(|active| &active.run.id == id);
                    }
                    started
                }
                None => false,
            }
        };
        self.changed(server_id, task_id);
        if started_before || !started_planned.is_empty() || started_unplanned {
            return Err(AutomationServiceError::AlreadyStarted);
        }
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
        before: Option<PageCursor>,
        limit: u32,
    ) -> Result<AutomationRunPage, AutomationServiceError> {
        let dir = self.server_dir(server_id).await?;
        if !instance_database_exists(&dir) {
            return Ok(AutomationRunPage { runs: Vec::new(), has_more: false });
        }
        let database = self.database(&dir).await?;
        let limit = limit.clamp(1, 200);
        let mut runs = store::task_runs(&database, task_id, before.as_ref(), limit + 1)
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
        before: Option<PageCursor>,
        limit: u32,
    ) -> Result<SkippedTriggerPage, AutomationServiceError> {
        let dir = self.server_dir(server_id).await?;
        if !instance_database_exists(&dir) {
            return Ok(SkippedTriggerPage { items: Vec::new(), has_more: false });
        }
        let database = self.database(&dir).await?;
        let limit = limit.clamp(1, 200);
        let mut items = store::task_skips(&database, task_id, before.as_ref(), limit + 1)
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
        self.server_dir(server_id).await?;
        let now = Utc::now();
        if from.max(now) >= to {
            return Ok(Vec::new());
        }
        let tasks: Vec<(String, String, Schedule, Option<u32>, TaskKey)> = {
            let runtime = self.runtime.lock().await;
            runtime
                .tasks
                .iter()
                .filter(|(key, slot)| {
                    key.server_id == server_id && slot.entry.enabled && slot.accepts_triggers()
                })
                .filter_map(|(key, slot)| {
                    let schedule = slot.schedule.clone()?;
                    Some((
                        key.task_id.clone(),
                        slot.entry.name.clone(),
                        schedule,
                        slot.entry.settings.max_runs,
                        key.clone(),
                    ))
                })
                .collect()
        };
        let mut planned = Vec::new();
        for (task_id, task_name, schedule, max_runs, key) in tasks {
            // 还剩几次：总执行次数减去已经开始的和排队中的（从现在数起，不是从区间起点）
            let mut remaining = match max_runs {
                Some(max) => {
                    let started = self.started_count(&key).await?;
                    let used = self
                        .runtime
                        .lock()
                        .await
                        .tasks
                        .get(&key)
                        .map_or(started, |slot| slot.quota_used(started));
                    Some(max.saturating_sub(used))
                }
                None => None,
            };
            let mut times = MissedTimes::default();
            // 有总执行次数时要从现在一个个数过来；没有时直接从区间起点开始（含起点）
            let mut after = if remaining.is_some() || from <= now {
                now
            } else {
                from - chrono::Duration::milliseconds(1)
            };
            for _ in 0..PLANNED_PER_TASK {
                if remaining == Some(0) {
                    break;
                }
                let Some(at) = schedule.next_after(after).filter(|at| *at < to) else {
                    break;
                };
                if let Some(left) = remaining.as_mut() {
                    *left -= 1;
                }
                if at >= from {
                    times.push(at);
                }
                after = at;
            }
            let times = times.into_segments();
            if !times.is_empty() {
                planned.push(AutomationPlannedRun { task_id, task_name, times });
            }
        }
        planned.sort_by_key(|item| item.times[0].start);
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
        let schedule = match &draft.trigger {
            AutomationTrigger::Schedule { cron_expression } => {
                Schedule::parse(cron_expression).ok()
            }
            AutomationTrigger::Event(_) => None,
        };
        DraftInspection {
            issues: check_draft(draft, now),
            next_run_at: schedule
                .as_ref()
                .and_then(|schedule| schedule.next_after(now)),
            time_zone: local_time_zone(),
            is_once: schedule.as_ref().is_some_and(Schedule::is_once),
            interval_max_minutes: INTERVAL_MAX_MINUTES,
            variables: draft_variables(draft),
            loops_without_wait: loops_without_wait(&draft.actions),
        }
    }

    fn format_condition(&self, condition: &ConditionGroup) -> String {
        condition_text::format(condition)
    }

    fn parse_condition(&self, text: &str) -> ConditionTextParse {
        match condition_text::parse(text) {
            Ok(condition) => ConditionTextParse { condition: Some(condition), error: None },
            Err(error) => ConditionTextParse { condition: None, error: Some(error) },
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
