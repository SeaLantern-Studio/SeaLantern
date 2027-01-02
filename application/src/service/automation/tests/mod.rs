//! 自动任务服务的测试：用假的服务器跑真实的存储和执行流程。

use super::engine::{Accepted, TriggerMode, schedule_trigger};
use super::{AutomationHost, CoreAutomationService, HostError, TaskKey, due};
use crate::host::HostCapabilities;
use crate::port::{AutomationService, DequeueTarget, InstanceService};
use crate::service::{
    CoreInstanceService, CoreSettingsService, LogEvent, ServerLifecycleEvent, ServerLifecycleKind,
};
use async_trait::async_trait;
use chrono::Timelike;
use sealantern_contract::AutomationServiceError;
use sealantern_contract::automation::{
    AutomationAction, AutomationEventKind, AutomationNotice, AutomationRun, AutomationSettings,
    AutomationTaskDraft, AutomationTrigger, BackupWhenRunning, CompareOp, Condition,
    ConditionCheck, ConditionGroup, ConditionItem, ConditionJoin, EventMatcher, ExitCheck,
    LogFormatStatus, LogPart, LoopExit, LoopRound, OpenTarget, PatternSegmentKind, RunNowOutcome,
    RunStatus, RunTriggerKind, SkipReason, StepStatus, WhenRunning, WhenUnmet,
};
use sealantern_contract::backup::BackupContentType;
use sealantern_contract::console::ConsoleLogLine;
use sealantern_core::instance::{InstanceId, InstanceSpec, LocalLaunch, StartupMode};
use sealantern_feature::config::SettingsManager;
use sealantern_feature::server::automation::AutomationTaskEntry;
use sealantern_feature::server::automation::task_store;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::broadcast;

mod catch_up;
mod dequeue;
mod events;
mod execution;
mod files;
mod logic;
mod planned;
mod queue;
mod restore;
mod timeline;

const SERVER: &str = "srv";

/// 一个实例目录里读得出来的任务定义（按文件名）。
async fn task_entries(dir: &std::path::Path) -> Vec<AutomationTaskEntry> {
    task_store::scan(dir)
        .await
        .unwrap()
        .into_iter()
        .filter_map(|file| file.parsed.ok().map(|document| document.entry))
        .collect()
}

/// 测试服务器上一个任务的键。
fn key(task_id: &str) -> TaskKey {
    TaskKey::new(SERVER, task_id)
}

/// 假的服务器：记下收到的命令，启动时可以自动输出启动完成。
struct FakeHost {
    running: std::sync::Mutex<HashMap<String, bool>>,
    /// 每台服务器最近一次启动的编号（停了也留着，停止事件要带上）；每启动一次加一。
    runs: std::sync::Mutex<HashMap<String, u64>>,
    next_run: std::sync::atomic::AtomicU64,
    commands: std::sync::Mutex<Vec<String>>,
    /// 每条命令发给了哪台服务器（和 `commands` 一一对应）。
    command_servers: std::sync::Mutex<Vec<String>>,
    /// 启动、停止、备份的调用顺序。
    calls: std::sync::Mutex<Vec<&'static str>>,
    /// 命令 → 服务器立刻输出的一行。
    replies: std::sync::Mutex<HashMap<String, String>>,
    /// 写进控制台的说明行。
    notes: std::sync::Mutex<Vec<String>>,
    logs: broadcast::Sender<LogEvent>,
    lifecycle: broadcast::Sender<ServerLifecycleEvent>,
    print_ready: bool,
    /// 停止时服务器一直不退出。
    stop_hangs: std::sync::atomic::AtomicBool,
    /// 备份做到一半停住，等 `backup_release` 放行。
    backup_waits: std::sync::atomic::AtomicBool,
    backup_release: tokio::sync::Notify,
    /// 软件语言。
    language: std::sync::Mutex<String>,
    /// 发命令时一直不返回（像命令发出去之前软件就退出了）；命令照样记下（记的是「要发」）。
    command_hangs: std::sync::atomic::AtomicBool,
    /// 用这个宿主的服务（查发命令时是哪一次执行在发）。
    service: std::sync::OnceLock<std::sync::Weak<CoreAutomationService<FakeHost>>>,
    /// 每条命令是哪个任务的哪个计划时间的执行发的（[`RunTrigger::planned_at`]，不是定时的为空）。
    sent: std::sync::Mutex<Vec<(String, Option<chrono::DateTime<chrono::Utc>>)>>,
}

fn log_event(line: &str) -> LogEvent {
    LogEvent {
        run: 0,
        instance_id: SERVER.into(),
        line: ConsoleLogLine {
            sequence: 1,
            timestamp: 0,
            source: "server".into(),
            line: line.into(),
        },
    }
}

impl FakeHost {
    fn new(print_ready: bool) -> Self {
        Self {
            running: std::sync::Mutex::new(HashMap::new()),
            runs: std::sync::Mutex::new(HashMap::new()),
            next_run: std::sync::atomic::AtomicU64::new(1),
            commands: std::sync::Mutex::new(Vec::new()),
            command_servers: std::sync::Mutex::new(Vec::new()),
            calls: std::sync::Mutex::new(Vec::new()),
            replies: std::sync::Mutex::new(HashMap::new()),
            notes: std::sync::Mutex::new(Vec::new()),
            logs: broadcast::channel(16).0,
            lifecycle: broadcast::channel(16).0,
            print_ready,
            stop_hangs: std::sync::atomic::AtomicBool::new(false),
            backup_waits: std::sync::atomic::AtomicBool::new(false),
            backup_release: tokio::sync::Notify::new(),
            language: std::sync::Mutex::new("zh-CN".into()),
            command_hangs: std::sync::atomic::AtomicBool::new(false),
            service: std::sync::OnceLock::new(),
            sent: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// 命令按（任务、计划时间）数：每个计划时间实际发了几次。
    fn sent_per_planned(&self) -> HashMap<(String, chrono::DateTime<chrono::Utc>), usize> {
        let mut counts = HashMap::new();
        for (task_id, at) in self.sent.lock().unwrap().iter() {
            if let Some(at) = at {
                *counts.entry((task_id.clone(), *at)).or_default() += 1;
            }
        }
        counts
    }

    /// 像服务器进程拉起或退出：拉起时是新的一次启动。
    fn set_running(&self, running: bool) {
        let was = self
            .running
            .lock()
            .unwrap()
            .insert(SERVER.into(), running)
            .unwrap_or(false);
        if running && !was {
            self.new_run(SERVER);
        }
    }

    fn new_run(&self, server_id: &str) -> u64 {
        let run = self
            .next_run
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.runs.lock().unwrap().insert(server_id.into(), run);
        run
    }

    /// 最近一次启动的编号（停了也是它）。
    fn last_run(&self) -> u64 {
        self.runs.lock().unwrap().get(SERVER).copied().unwrap_or(0)
    }

    fn commands(&self) -> Vec<String> {
        self.commands.lock().unwrap().clone()
    }

    fn notes(&self) -> Vec<String> {
        self.notes.lock().unwrap().clone()
    }

    fn calls(&self) -> Vec<&'static str> {
        self.calls.lock().unwrap().clone()
    }

    fn reply(&self, command: &str, line: &str) {
        self.replies
            .lock()
            .unwrap()
            .insert(command.into(), line.into());
    }

    /// 现在这个进程（最近一次启动的）输出一行。
    fn print(&self, line: &str) {
        self.print_from(self.last_run(), line);
    }

    /// 第 `run` 次启动的进程输出一行（旧进程晚到的输出用它）。
    fn print_from(&self, run: u64, line: &str) {
        let mut event = log_event(line);
        event.run = run;
        let _ = self.logs.send(event);
    }

    fn change(&self, kind: ServerLifecycleKind) {
        let _ = self.lifecycle.send(ServerLifecycleEvent {
            instance_id: SERVER.into(),
            kind,
            run: self.last_run(),
        });
    }
}

#[async_trait]
impl AutomationHost for FakeHost {
    async fn is_running(&self, server_id: &str) -> Result<bool, HostError> {
        Ok(self
            .running
            .lock()
            .unwrap()
            .get(server_id)
            .copied()
            .unwrap_or(false))
    }

    async fn start(&self, server_id: &str) -> Result<(), HostError> {
        self.calls.lock().unwrap().push("start");
        self.running.lock().unwrap().insert(server_id.into(), true);
        let run = self.new_run(server_id);
        if self.print_ready {
            let logs = self.logs.clone();
            let server_id = server_id.to_owned();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(50)).await;
                let _ = logs.send(LogEvent {
                    run,
                    instance_id: server_id,
                    line: ConsoleLogLine {
                        sequence: 1,
                        timestamp: 0,
                        source: "server".into(),
                        line: "[Server thread/INFO]: Done (1.234s)! For help, type \"help\"".into(),
                    },
                });
            });
        }
        Ok(())
    }

    async fn stop(&self, server_id: &str, _force_after: Option<Duration>) -> Result<(), HostError> {
        self.calls.lock().unwrap().push("stop");
        if self.stop_hangs.load(std::sync::atomic::Ordering::Relaxed) {
            std::future::pending::<()>().await;
        }
        self.running.lock().unwrap().insert(server_id.into(), false);
        // 和真的宿主一样：停下来的状态变化在 stop 返回前就发出了
        self.change(ServerLifecycleKind::Stopped);
        Ok(())
    }

    async fn restart(&self, server_id: &str) -> Result<(), HostError> {
        self.start(server_id).await
    }

    fn current_run(&self, server_id: &str) -> Option<u64> {
        let running = self
            .running
            .lock()
            .unwrap()
            .get(server_id)
            .copied()
            .unwrap_or(false);
        running
            .then(|| self.runs.lock().unwrap().get(server_id).copied())
            .flatten()
    }

    async fn send_command(&self, server_id: &str, command: &str) -> Result<(), HostError> {
        // 哪一次执行在发：这台服务器上正在执行、动作里有这条命令的那个任务
        if let Some(service) = self.service.get().and_then(std::sync::Weak::upgrade) {
            let runtime = service.runtime.lock().await;
            let sender = runtime.tasks.iter().find_map(|(key, slot)| {
                let active = slot.active.as_ref()?;
                let has = slot.entry.actions.iter().any(|action| {
                    matches!(action, AutomationAction::Command { text, .. } if text.trim() == command)
                });
                (key.server_id == server_id && has)
                    .then(|| (key.task_id.clone(), active.run.trigger.planned_at))
            });
            if let Some(sender) = sender {
                self.sent.lock().unwrap().push(sender);
            }
        }
        self.commands.lock().unwrap().push(command.into());
        self.command_servers.lock().unwrap().push(server_id.into());
        if self
            .command_hangs
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            std::future::pending::<()>().await;
        }
        let reply = self.replies.lock().unwrap().get(command).cloned();
        if let Some(line) = reply {
            self.print(&line);
        }
        Ok(())
    }

    fn subscribe_logs(&self) -> broadcast::Receiver<LogEvent> {
        self.logs.subscribe()
    }

    fn subscribe_lifecycle(&self) -> broadcast::Receiver<ServerLifecycleEvent> {
        self.lifecycle.subscribe()
    }

    async fn backup(
        &self,
        server_id: &str,
        _contents: &[BackupContentType],
    ) -> Result<String, HostError> {
        if self.is_running(server_id).await? {
            return Err(HostError { detail: "server is running".into() });
        }
        if self.backup_waits.load(std::sync::atomic::Ordering::Relaxed) {
            self.backup_release.notified().await;
        }
        self.calls.lock().unwrap().push("backup");
        Ok("backup-1.zip".into())
    }

    async fn console_note(&self, _server_id: &str, line: String) {
        // 和真的一样：说明行也进控制台日志（来源是软件）
        let mut event = log_event(&line);
        event.line.source = "sealantern".into();
        let _ = self.logs.send(event);
        self.notes.lock().unwrap().push(line);
    }

    async fn skip_keep(&self) -> u32 {
        500
    }

    async fn language(&self) -> String {
        self.language.lock().unwrap().clone()
    }
}

struct Fixture {
    service: Arc<CoreAutomationService<FakeHost>>,
    dir: PathBuf,
    _root: TempRoot,
}

struct TempRoot(PathBuf);

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Fixture {
    async fn new(print_ready: bool) -> Self {
        Self::with_core(print_ready, "paper").await
    }

    /// 指定服务器的核心类型（`""` 表示认不出，没有内置日志格式）。
    async fn with_core(print_ready: bool, core_type: &str) -> Self {
        Self::build(print_ready, core_type, HostCapabilities::DESKTOP).await
    }

    /// 没有桌面的宿主（独立服务端）。
    async fn without_desktop() -> Self {
        Self::build(false, "paper", HostCapabilities::default()).await
    }

    async fn build(print_ready: bool, core_type: &str, capabilities: HostCapabilities) -> Self {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root = std::env::temp_dir()
            .join(format!("sealantern-automation-{}-{stamp}-{seq}", std::process::id()));
        let manager = SettingsManager::load(root.join("settings.json"))
            .await
            .unwrap();
        let settings = Arc::new(CoreSettingsService::with_manager(manager));
        let instance = Arc::new(CoreInstanceService::new(settings));
        let dir = root.join("instances").join(SERVER);
        std::fs::create_dir_all(&dir).unwrap();
        let mut instance_spec = spec(dir.clone());
        instance_spec.core_type = core_type.into();
        InstanceService::create(instance.as_ref(), instance_spec)
            .await
            .unwrap();
        let service =
            CoreAutomationService::new(instance, FakeHost::new(print_ready), capabilities);
        let _ = service.host.service.set(Arc::downgrade(&service));
        Self { service, dir, _root: TempRoot(root) }
    }

    /// 在 `root` 下建（`create`）或重新打开测试服务器，像软件退出后重新启动那样；
    /// 不在结束时删目录（调用的一方删）。
    async fn at(root: &Path, create: bool) -> Self {
        let manager = SettingsManager::load(root.join("settings.json"))
            .await
            .unwrap();
        let settings = Arc::new(CoreSettingsService::with_manager(manager));
        let instance = Arc::new(CoreInstanceService::new(settings));
        let dir = root.join("instances").join(SERVER);
        if create {
            std::fs::create_dir_all(&dir).unwrap();
            InstanceService::create(instance.as_ref(), spec(dir.clone()))
                .await
                .unwrap();
        }
        let service =
            CoreAutomationService::new(instance, FakeHost::new(false), HostCapabilities::DESKTOP);
        let _ = service.host.service.set(Arc::downgrade(&service));
        Self {
            service,
            dir,
            _root: TempRoot(root.join("kept-by-caller")),
        }
    }

    fn host(&self) -> &FakeHost {
        &self.service.host
    }

    /// 像宿主那样订阅提醒，再说准备好。
    fn notices(&self) -> broadcast::Receiver<AutomationNotice> {
        let receiver = self.service.subscribe_notices();
        self.service.notices_ready();
        receiver
    }

    /// 像软件关掉那样：内存里不再有这个任务（下次读文件时当成新读到的）。
    async fn forget(&self, task_id: &str) {
        self.service
            .runtime
            .lock()
            .await
            .tasks
            .remove(&key(task_id));
    }

    /// 在软件外面改任务文件（还没重新读）。
    async fn edit_file(&self, task_id: &str, change: impl FnOnce(&mut AutomationTaskEntry)) {
        let file = task_store::scan(&self.dir)
            .await
            .unwrap()
            .into_iter()
            .find(|file| {
                file.parsed
                    .as_ref()
                    .is_ok_and(|document| document.entry.id == task_id)
            })
            .unwrap();
        let mut entry = file.parsed.as_ref().unwrap().entry.clone();
        change(&mut entry);
        task_store::save(&self.dir, Some(&file.path), &entry, file.created())
            .await
            .unwrap();
    }

    /// 重新读这台服务器的任务文件。
    async fn reload(&self) {
        self.service.sync_server(SERVER, &self.dir).await.unwrap();
    }

    async fn run_count(&self, task_id: &str) -> u32 {
        self.service
            .get(SERVER, task_id)
            .await
            .unwrap()
            .unwrap()
            .run_count
    }

    /// 取消正在执行的那一次。
    async fn cancel_current(&self, task_id: &str) {
        let active = self.service.active_runs(SERVER, task_id).await.unwrap();
        if let Some(run) = active.first() {
            self.service.cancel(SERVER, task_id, &run.id).await.unwrap();
        }
    }

    /// 等后台推算错过时间点的都算完、处理完（见 `fire_due`：处理完才去掉「推算中」）。
    async fn due_settled(&self) {
        for _ in 0..500 {
            let computing = self
                .service
                .runtime
                .lock()
                .await
                .tasks
                .values()
                .any(|slot| slot.computing.is_some());
            if !computing {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("missed times never finished computing");
    }

    /// 等这个任务没有正在执行和排队的。
    async fn settle(&self, task_id: &str) {
        for _ in 0..500 {
            if self
                .service
                .active_runs(SERVER, task_id)
                .await
                .unwrap()
                .is_empty()
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("task {task_id} did not finish");
    }

    /// 等第一步开始执行并写进数据库。
    async fn first_step_started(&self, task_id: &str) {
        for _ in 0..500 {
            let page = self
                .service
                .task_runs(SERVER, task_id, None, 1)
                .await
                .unwrap();
            if page.runs.first().is_some_and(|run| !run.steps.is_empty()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("task {task_id} did not start");
    }

    async fn only_run(&self, task_id: &str) -> sealantern_contract::automation::AutomationRun {
        let page = self
            .service
            .task_runs(SERVER, task_id, None, 10)
            .await
            .unwrap();
        assert_eq!(page.runs.len(), 1, "expected exactly one run");
        page.runs.into_iter().next().unwrap()
    }
}

fn spec(directory: PathBuf) -> InstanceSpec {
    spec_for(SERVER, directory)
}

fn spec_for(server_id: &str, directory: PathBuf) -> InstanceSpec {
    let startup_target = directory.join("server.jar");
    InstanceSpec {
        id: InstanceId::new(server_id).unwrap(),
        name: "测试服".into(),
        aliases: Vec::new(),
        core_type: "paper".into(),
        core_version: "1.20.4".into(),
        game_version: "1.20.4".into(),
        required_java: None,
        directory,
        port: 25565,
        max_memory_mib: 1024,
        min_memory_mib: 512,
        created_at_unix_secs: 0,
        last_started_at_unix_secs: None,
        server_metadata: None,
        launch: LocalLaunch {
            startup_mode: StartupMode::Jar,
            startup_target: Some(startup_target),
            custom_command: None,
            custom_executable: None,
            custom_arguments: Vec::new(),
            java_executable: None,
            jvm_arguments: Vec::new(),
        },
    }
}

fn draft(actions: Vec<AutomationAction>) -> AutomationTaskDraft {
    AutomationTaskDraft {
        server_id: SERVER.into(),
        name: "每日公告".into(),
        icon: None,
        icon_color: None,
        enabled: true,
        trigger: AutomationTrigger::Schedule { cron_expression: "0 0 4 * * *".into() },
        actions,
        settings: AutomationSettings::default(),
    }
}

fn command(id: &str, text: &str, when_unmet: WhenUnmet) -> AutomationAction {
    AutomationAction::Command {
        id: id.into(),
        text: text.into(),
        when_unmet,
    }
}

fn wait(id: &str, seconds: u32) -> AutomationAction {
    AutomationAction::Wait { id: id.into(), seconds }
}

fn matcher(event: AutomationEventKind) -> EventMatcher {
    EventMatcher {
        event,
        players: Vec::new(),
        keyword: String::new(),
        prefix_pattern: String::new(),
        body_pattern: String::new(),
    }
}

fn custom(pattern: &str) -> EventMatcher {
    EventMatcher {
        body_pattern: pattern.into(),
        ..matcher(AutomationEventKind::Custom)
    }
}

fn on_event(matcher: EventMatcher, actions: Vec<AutomationAction>) -> AutomationTaskDraft {
    AutomationTaskDraft {
        trigger: AutomationTrigger::Event(matcher),
        ..draft(actions)
    }
}

fn listen(
    matcher: EventMatcher,
    timeout_seconds: u32,
    on_match: Vec<AutomationAction>,
    on_timeout: Vec<AutomationAction>,
) -> AutomationAction {
    AutomationAction::Listen {
        id: "l".into(),
        matcher,
        timeout_seconds,
        on_match,
        on_timeout,
    }
}

fn backup(when_running: BackupWhenRunning) -> AutomationAction {
    AutomationAction::Backup {
        id: "b".into(),
        contents: vec![BackupContentType::World],
        when_running,
    }
}

impl Fixture {
    /// 开始按事件触发，等订阅好再返回。
    async fn dispatch(&self) -> tokio::sync::watch::Sender<bool> {
        let (stop, receiver) = tokio::sync::watch::channel(false);
        let service = self.service.clone();
        tokio::spawn(async move { service.dispatch_events(receiver).await });
        while self.host().lifecycle.receiver_count() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        stop
    }

    /// 等这个任务有 `count` 条执行记录，并且都执行完。
    async fn runs(
        &self,
        task_id: &str,
        count: usize,
    ) -> Vec<sealantern_contract::automation::AutomationRun> {
        for _ in 0..500 {
            let page = self
                .service
                .task_runs(SERVER, task_id, None, 50)
                .await
                .unwrap();
            if page.runs.len() >= count
                && self
                    .service
                    .active_runs(SERVER, task_id)
                    .await
                    .unwrap()
                    .is_empty()
            {
                return page.runs;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("task {task_id} did not reach {count} runs");
    }
}

/// 等这个任务正在执行的那一次的「能不能取消」变成 `cancellable`。
async fn wait_cancellable(fixture: &Fixture, task_id: &str, cancellable: bool) -> String {
    for _ in 0..500 {
        let tasks = fixture.service.list(SERVER).await.unwrap();
        if let Some(running) = tasks
            .iter()
            .find(|task| task.id == task_id)
            .and_then(|task| task.running.as_ref())
            .filter(|running| running.cancellable == cancellable)
        {
            return running.run_id.clone();
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("cancellable never became {cancellable}");
}

/// 每分钟一次的任务，假装软件上次检查到 `base` 后就没再运行，然后在 `now` 重新读入。
async fn restart_after_gap(
    fixture: &Fixture,
    settings: AutomationSettings,
) -> (String, chrono::DateTime<chrono::Utc>) {
    restart_after_gap_with(fixture, settings, vec![command("a1", "say hi", WhenUnmet::Skip)]).await
}

/// [`restart_after_gap`]，任务的动作是 `actions`。
async fn restart_after_gap_with(
    fixture: &Fixture,
    settings: AutomationSettings,
    actions: Vec<AutomationAction>,
) -> (String, chrono::DateTime<chrono::Utc>) {
    let mut every_minute = draft(actions);
    every_minute.trigger = AutomationTrigger::Schedule { cron_expression: "0 * * * * *".into() };
    every_minute.settings = settings;
    let task = fixture.service.create(every_minute).await.unwrap();
    let now = chrono::Utc::now().timestamp();
    let minute = chrono::DateTime::from_timestamp(now - now.rem_euclid(60), 0).unwrap();
    let base = minute - chrono::Duration::minutes(20);
    let database = sealantern_feature::server::open_instance_database(&fixture.dir)
        .await
        .unwrap();
    sealantern_feature::server::automation::store::reset_progress(
        &database,
        &task.id,
        Some(base),
        &[],
    )
    .await
    .unwrap();
    // 内存里的状态清掉，像软件重新启动一样从任务文件和数据库读入
    fixture.service.runtime.lock().await.tasks.clear();
    fixture.service.reload_all().await.unwrap();
    (task.id, base)
}

/// 直接在实例数据库上执行一条语句（模拟数据库出错：把表改名，之后改回来）。
async fn sql(fixture: &Fixture, statement: &str) {
    let database = sealantern_feature::server::open_instance_database(&fixture.dir)
        .await
        .unwrap();
    database
        .execute(statement, Vec::<sealantern_infra::persistence::SqlValue>::new())
        .await
        .unwrap();
}

async fn saved_checkpoint(
    fixture: &Fixture,
    task_id: &str,
) -> Option<chrono::DateTime<chrono::Utc>> {
    let database = sealantern_feature::server::open_instance_database(&fixture.dir)
        .await
        .unwrap();
    sealantern_feature::server::automation::store::checked_until(&database, task_id)
        .await
        .unwrap()
}

async fn all_runs(fixture: &Fixture, task_id: &str) -> Vec<AutomationRun> {
    fixture
        .service
        .task_runs(SERVER, task_id, None, 200)
        .await
        .unwrap()
        .runs
}

/// 一条错过记录里的所有时间点。
fn missed_times(run: &AutomationRun) -> Vec<chrono::DateTime<chrono::Utc>> {
    let mut times = Vec::new();
    for segment in &run.missed {
        for index in 0..segment.count {
            times.push(
                segment.start
                    + chrono::Duration::seconds(i64::from(segment.step_seconds) * i64::from(index)),
            );
        }
    }
    times
}

/// 等这台假服务器至少收到 `count` 条命令。
async fn commands_reach(fixture: &Fixture, count: usize) {
    for _ in 0..500 {
        if fixture.host().commands().len() >= count {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("expected {count} commands, got {:?}", fixture.host().commands());
}

/// 在 `root` 下建好测试服务器，像软件上次检查到 `base` 后就没再运行；返回任务和 `base`。
/// 用两个服务（同一个目录）模拟退出前后：前一个丢掉不管，像软件突然退出。
async fn exit_scenario(
    root: &Path,
    settings: AutomationSettings,
    actions: Vec<AutomationAction>,
) -> (Fixture, String, chrono::DateTime<chrono::Utc>) {
    let fixture = Fixture::at(root, true).await;
    fixture.host().set_running(true);
    let (task_id, base) = restart_after_gap_with(&fixture, settings, actions).await;
    (fixture, task_id, base)
}

/// 退出后重新启动：新的服务读同一个目录，先把上次没跑完的记成中断。
async fn restarted(root: &Path) -> Fixture {
    let fixture = Fixture::at(root, false).await;
    fixture.host().set_running(true);
    fixture.service.recover().await;
    fixture
}

fn temp_root(name: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir()
        .join(format!("sealantern-automation-{name}-{}-{stamp}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn condition(left: &str, op: CompareOp, right: &str) -> ConditionGroup {
    ConditionGroup {
        join: ConditionJoin::All,
        items: vec![ConditionItem::Condition(Condition {
            left: left.into(),
            op,
            right: right.into(),
        })],
    }
}

fn when(
    id: &str,
    condition: ConditionGroup,
    on_true: Vec<AutomationAction>,
    on_false: Vec<AutomationAction>,
) -> AutomationAction {
    AutomationAction::If {
        id: id.into(),
        condition,
        on_true,
        on_false,
    }
}

fn repeat(
    id: &str,
    times: &str,
    exit: Option<LoopExit>,
    body: Vec<AutomationAction>,
    on_exit_unmet: Vec<AutomationAction>,
) -> AutomationAction {
    AutomationAction::Loop {
        id: id.into(),
        times: times.into(),
        variable: "i".into(),
        exit,
        body,
        on_exit_unmet,
    }
}

fn set(id: &str, name: &str, value: &str) -> AutomationAction {
    AutomationAction::SetVariable {
        id: id.into(),
        name: name.into(),
        value: value.into(),
    }
}

fn say(id: &str, text: &str) -> AutomationAction {
    command(id, &format!("say {text}"), WhenUnmet::Fail)
}

async fn run_once(actions: Vec<AutomationAction>) -> (Fixture, AutomationRun) {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let task = fixture.service.create(draft(actions)).await.unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.settle(&task.id).await;
    let run = fixture.only_run(&task.id).await;
    (fixture, run)
}
