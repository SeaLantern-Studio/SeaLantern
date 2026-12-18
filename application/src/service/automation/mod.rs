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

mod api;
mod due;
mod engine;
mod host;
mod log_format;
mod notice;
mod restore;
mod scheduler;
mod sync;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use chrono::{DateTime, FixedOffset, Utc};
use sealantern_contract::AutomationServiceError;
use sealantern_contract::automation::{
    AutomationChanged, AutomationFileProblem, AutomationRun, AutomationTrigger, RunStatus,
    RunningState, WhenRunning,
};
use sealantern_core::instance::InstanceId;
use sealantern_feature::server::automation::task_store::{self, Fingerprint};
use sealantern_feature::server::automation::{
    AutomationTaskEntry, CompiledMatcher, Schedule, store,
};
use sealantern_feature::server::{InstanceDatabase, open_instance_database};
use tokio::sync::{Mutex, broadcast, watch};

pub use host::{AutomationHost, HostError, ServerHost};

use crate::host::HostCapabilities;
use crate::port::InstanceService;

use super::CoreInstanceService;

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
    /// 文件内容的版本号（见 [`AutomationTask::revision`](sealantern_contract::automation::AutomationTask::revision)）。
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

    async fn server_dir(&self, server_id: &str) -> Result<PathBuf, AutomationServiceError> {
        let id = InstanceId::new(server_id).map_err(|_| AutomationServiceError::ServerNotFound)?;
        self.instance
            .find(&id)
            .await
            .map_err(storage_error)?
            .map(|instance| instance.directory)
            .ok_or(AutomationServiceError::ServerNotFound)
    }

    async fn database(&self, dir: &Path) -> Result<InstanceDatabase, AutomationServiceError> {
        open_instance_database(dir).await.map_err(storage_error)
    }
}

/// 结束状态是否算失败（发失败提醒用）。
fn is_failure(status: RunStatus) -> bool {
    matches!(status, RunStatus::Failed)
}
