//! 自动任务服务的测试：用假的服务器跑真实的存储和执行流程。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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
use tokio::sync::broadcast;

use super::engine::{Accepted, TriggerMode, schedule_trigger};
use super::{AutomationHost, CoreAutomationService, HostError, TaskKey, due};
use crate::host::HostCapabilities;
use crate::port::{AutomationService, DequeueTarget, InstanceService};
use crate::service::{
    CoreInstanceService, CoreSettingsService, LogEvent, ServerLifecycleEvent, ServerLifecycleKind,
};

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

#[tokio::test]
async fn tasks_are_written_to_task_files() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![command("a1", "say hi", WhenUnmet::Skip)]))
        .await
        .unwrap();
    assert!(task.next_run_at.is_some());

    let entries = task_entries(&fixture.dir).await;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "每日公告");

    let mut changed = draft(vec![command("a1", "say bye", WhenUnmet::Skip)]);
    changed.name = "  晚间公告 ".into();
    let task = fixture
        .service
        .update(SERVER, &task.id, changed, None)
        .await
        .unwrap();
    assert_eq!(task.draft.name, "晚间公告");

    let listed = fixture.service.list(SERVER).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, task.id);

    fixture
        .service
        .delete(SERVER, &task.id, None)
        .await
        .unwrap();
    assert!(fixture.service.list(SERVER).await.unwrap().is_empty());
    assert!(task_entries(&fixture.dir).await.is_empty());
}

#[tokio::test]
async fn invalid_tasks_are_rejected() {
    let fixture = Fixture::new(false).await;
    let error = fixture.service.create(draft(vec![])).await.unwrap_err();
    assert_eq!(error, AutomationServiceError::InvalidInput);

    let mut once = draft(vec![command("a1", "say hi", WhenUnmet::Skip)]);
    once.trigger = AutomationTrigger::Schedule {
        cron_expression: "0 0 4 1 1 * 2020".into(),
    };
    assert_eq!(
        fixture.service.create(once.clone()).await.unwrap_err(),
        AutomationServiceError::OncePassed
    );

    once.enabled = false;
    let task = fixture.service.create(once).await.unwrap();
    assert_eq!(task.draft.settings.max_runs, Some(1));
    assert_eq!(
        fixture
            .service
            .set_enabled(SERVER, &task.id, true)
            .await
            .unwrap_err(),
        AutomationServiceError::OncePassed
    );

    let mut other = draft(vec![command("a1", "say hi", WhenUnmet::Skip)]);
    other.server_id = "missing".into();
    assert_eq!(
        fixture.service.create(other).await.unwrap_err(),
        AutomationServiceError::ServerNotFound
    );
}

#[tokio::test]
async fn run_now_executes_commands_and_records_each_step() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let task = fixture
        .service
        .create(draft(vec![command("a1", "/say 1\n\n  say 2  ", WhenUnmet::Fail)]))
        .await
        .unwrap();

    assert_eq!(fixture.service.run_now(SERVER, &task.id).await.unwrap(), RunNowOutcome::Started);
    fixture.settle(&task.id).await;

    assert_eq!(fixture.host().commands(), vec!["say 1", "say 2"]);
    let run = fixture.only_run(&task.id).await;
    assert_eq!(run.status, RunStatus::Succeeded);
    assert_eq!(run.steps.len(), 1);
    assert_eq!(run.steps[0].number, 1);
    assert_eq!(run.steps[0].status, StepStatus::Succeeded);
    assert!(run.finished_at.is_some());

    // 手动执行不计入总执行次数
    let task = fixture
        .service
        .get(SERVER, &task.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(task.run_count, 0);
    assert_eq!(task.last_run.unwrap().status, RunStatus::Succeeded);
}

#[tokio::test]
async fn unmet_conditions_skip_or_fail_as_configured() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![
            command("a1", "say 1", WhenUnmet::Skip),
            command("a2", "say 2", WhenUnmet::Fail),
            command("a3", "say 3", WhenUnmet::Skip),
        ]))
        .await
        .unwrap();

    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.settle(&task.id).await;

    let run = fixture.only_run(&task.id).await;
    assert_eq!(run.status, RunStatus::Failed);
    let error = run.error.unwrap();
    assert_eq!(error.step, Some(2));
    assert_eq!(error.message.code, "server_not_running");
    let statuses: Vec<_> = run.steps.iter().map(|step| step.status).collect();
    assert_eq!(statuses, vec![StepStatus::Skipped, StepStatus::Failed]);
    assert!(fixture.host().commands().is_empty());
}

#[tokio::test]
async fn skipped_steps_mark_the_run_as_succeeded_with_skips() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![command("a1", "say 1", WhenUnmet::Skip)]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.settle(&task.id).await;
    assert_eq!(fixture.only_run(&task.id).await.status, RunStatus::SucceededWithSkips);
}

#[tokio::test]
async fn manual_run_while_running_is_refused_when_the_task_skips_overlaps() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![wait("w", 1)]))
        .await
        .unwrap();
    assert_eq!(fixture.service.run_now(SERVER, &task.id).await.unwrap(), RunNowOutcome::Started);
    assert_eq!(
        fixture.service.run_now(SERVER, &task.id).await.unwrap_err(),
        AutomationServiceError::TaskRunning
    );
    let viewed = fixture
        .service
        .get(SERVER, &task.id)
        .await
        .unwrap()
        .unwrap();
    assert!(!viewed.can_enqueue);
    assert_eq!(viewed.running.unwrap().queued, 0);
    // 用户自己点的，不记未执行
    fixture.settle(&task.id).await;
    let skipped = fixture
        .service
        .skipped_triggers(SERVER, &task.id, None, 10)
        .await
        .unwrap();
    assert!(skipped.items.is_empty());
}

#[tokio::test]
async fn manual_runs_queue_behind_the_active_one_and_can_be_removed() {
    let fixture = Fixture::new(false).await;
    let mut queued = draft(vec![wait("w", 1)]);
    queued.settings.when_running = WhenRunning::Queue;
    queued.settings.queue_limit = 2;
    let task = fixture.service.create(queued).await.unwrap();
    assert!(task.can_enqueue);

    assert_eq!(fixture.service.run_now(SERVER, &task.id).await.unwrap(), RunNowOutcome::Started);
    assert_eq!(fixture.service.run_now(SERVER, &task.id).await.unwrap(), RunNowOutcome::Queued);
    assert_eq!(fixture.service.run_now(SERVER, &task.id).await.unwrap(), RunNowOutcome::Queued);
    // 和界面一致：排队满了不能再排
    assert_eq!(
        fixture.service.run_now(SERVER, &task.id).await.unwrap_err(),
        AutomationServiceError::QueueFull
    );

    let active = fixture.service.active_runs(SERVER, &task.id).await.unwrap();
    assert_eq!(active.len(), 3);
    assert_eq!(active[0].status, RunStatus::Running);
    assert_eq!(active[1].status, RunStatus::Queued);
    let viewed = fixture
        .service
        .get(SERVER, &task.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(viewed.running.unwrap().queued, 2);
    assert!(!viewed.can_enqueue);

    // 正在执行时不能删除
    assert_eq!(
        fixture
            .service
            .delete(SERVER, &task.id, None)
            .await
            .unwrap_err(),
        AutomationServiceError::TaskRunning
    );

    fixture
        .service
        .dequeue(SERVER, &task.id, DequeueTarget::Runs(vec![active[2].id.clone()]))
        .await
        .unwrap();
    fixture.settle(&task.id).await;

    let page = fixture
        .service
        .task_runs(SERVER, &task.id, None, 10)
        .await
        .unwrap();
    assert_eq!(page.runs.len(), 2, "the removed run leaves no record");
    assert!(
        page.runs
            .iter()
            .all(|run| run.status == RunStatus::Succeeded)
    );
    assert!(page.runs.iter().any(|run| run.queued_at.is_some()));
}

#[tokio::test]
async fn cancelling_stops_the_current_wait() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![wait("w", 3600), command("a2", "say never", WhenUnmet::Skip)]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.first_step_started(&task.id).await;
    fixture.cancel_current(&task.id).await;
    fixture.settle(&task.id).await;

    let run = fixture.only_run(&task.id).await;
    assert_eq!(run.status, RunStatus::Cancelled);
    assert_eq!(run.steps.len(), 1);
}

#[tokio::test]
async fn cancelling_stops_waiting_for_the_server_to_stop() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    fixture
        .host()
        .stop_hangs
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let stop = AutomationAction::Stop {
        id: "s".into(),
        when_unmet: WhenUnmet::Skip,
        force_after_seconds: None,
    };
    let task = fixture.service.create(draft(vec![stop])).await.unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.first_step_started(&task.id).await;
    fixture.cancel_current(&task.id).await;
    fixture.settle(&task.id).await;

    let run = fixture.only_run(&task.id).await;
    assert_eq!(run.status, RunStatus::Cancelled);
}

#[tokio::test]
async fn automatic_triggers_while_running_are_skipped_and_noticed_once() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![wait("w", 3600)]))
        .await
        .unwrap();
    let mut notices = fixture.notices();

    assert_eq!(
        fixture
            .service
            .trigger(&key(&task.id), schedule_trigger(), TriggerMode::Auto, None)
            .await
            .unwrap(),
        Accepted::Started
    );
    assert_eq!(
        fixture
            .service
            .trigger(&key(&task.id), schedule_trigger(), TriggerMode::Auto, None)
            .await
            .unwrap(),
        Accepted::Skipped
    );
    assert_eq!(
        fixture
            .service
            .trigger(&key(&task.id), schedule_trigger(), TriggerMode::Auto, None)
            .await
            .unwrap(),
        Accepted::Skipped
    );

    let viewed = fixture
        .service
        .get(SERVER, &task.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(viewed.skipped_unseen, 2);
    assert_eq!(viewed.run_count, 1);
    let skips = fixture
        .service
        .skipped_triggers(SERVER, &task.id, None, 10)
        .await
        .unwrap();
    assert_eq!(skips.items.len(), 2);
    assert_eq!(skips.items[0].reason, SkipReason::Running);

    // 只在第一次没执行时提醒
    assert!(matches!(notices.try_recv(), Ok(AutomationNotice::Skipped { .. })));
    assert!(notices.try_recv().is_err());

    fixture
        .service
        .mark_skipped_seen(SERVER, &task.id)
        .await
        .unwrap();
    let viewed = fixture
        .service
        .get(SERVER, &task.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(viewed.skipped_unseen, 0);

    fixture.cancel_current(&task.id).await;
    fixture.settle(&task.id).await;
}

#[tokio::test]
async fn queue_limit_and_rate_limit_apply_to_automatic_triggers() {
    let fixture = Fixture::new(false).await;
    let mut queued = draft(vec![wait("w", 3600)]);
    queued.settings.when_running = WhenRunning::Queue;
    queued.settings.queue_limit = 1;
    queued.settings.rate_limit_per_minute = 3;
    let task = fixture.service.create(queued).await.unwrap();

    let mut results = Vec::new();
    for _ in 0..4 {
        results.push(
            fixture
                .service
                .trigger(&key(&task.id), schedule_trigger(), TriggerMode::Auto, None)
                .await
                .unwrap(),
        );
    }
    assert_eq!(
        results,
        vec![Accepted::Started, Accepted::Queued, Accepted::Skipped, Accepted::Skipped]
    );

    let skips = fixture
        .service
        .skipped_triggers(SERVER, &task.id, None, 10)
        .await
        .unwrap();
    let reasons: Vec<_> = skips
        .items
        .iter()
        .rev()
        .map(|skip| (skip.reason, skip.limit))
        .collect();
    // 第三次排队已满；第四次时 60 秒内已接受 2 次，没到 3 次，仍是排队已满
    assert_eq!(
        reasons,
        vec![(SkipReason::QueueFull, Some(1)), (SkipReason::QueueFull, Some(1))]
    );

    // 停用时排队的移出，正在执行的继续
    fixture
        .service
        .set_enabled(SERVER, &task.id, false)
        .await
        .unwrap();
    assert_eq!(
        fixture
            .service
            .active_runs(SERVER, &task.id)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        fixture
            .service
            .trigger(&key(&task.id), schedule_trigger(), TriggerMode::Auto, None)
            .await
            .unwrap(),
        Accepted::Ignored
    );
    fixture.cancel_current(&task.id).await;
    fixture.settle(&task.id).await;
}

#[tokio::test]
async fn rate_limit_skips_triggers_beyond_the_per_minute_limit() {
    let fixture = Fixture::new(false).await;
    let mut quick = draft(vec![command("a1", "say hi", WhenUnmet::Skip)]);
    quick.settings.rate_limit_per_minute = 2;
    let task = fixture.service.create(quick).await.unwrap();

    for expected in [Accepted::Started, Accepted::Started, Accepted::Skipped] {
        assert_eq!(
            fixture
                .service
                .trigger(&key(&task.id), schedule_trigger(), TriggerMode::Auto, None)
                .await
                .unwrap(),
            expected
        );
        fixture.settle(&task.id).await;
    }
    let skips = fixture
        .service
        .skipped_triggers(SERVER, &task.id, None, 10)
        .await
        .unwrap();
    assert_eq!(skips.items[0].reason, SkipReason::RateLimit);
    assert_eq!(skips.items[0].limit, Some(2));

    // 手动执行不受次数保护
    assert_eq!(fixture.service.run_now(SERVER, &task.id).await.unwrap(), RunNowOutcome::Started);
    fixture.settle(&task.id).await;
}

#[tokio::test]
async fn reaching_max_runs_disables_the_task() {
    let fixture = Fixture::new(false).await;
    let mut limited = draft(vec![command("a1", "say hi", WhenUnmet::Skip)]);
    limited.settings.max_runs = Some(2);
    let task = fixture.service.create(limited).await.unwrap();

    for _ in 0..2 {
        fixture
            .service
            .trigger(&key(&task.id), schedule_trigger(), TriggerMode::Auto, None)
            .await
            .unwrap();
        fixture.settle(&task.id).await;
    }
    let viewed = fixture
        .service
        .get(SERVER, &task.id)
        .await
        .unwrap()
        .unwrap();
    assert!(!viewed.draft.enabled);
    assert_eq!(viewed.run_count, 2);
    assert!(viewed.next_run_at.is_none());
    assert!(!task_entries(&fixture.dir).await[0].enabled);

    // 重新启用后重新计数
    let viewed = fixture
        .service
        .set_enabled(SERVER, &task.id, true)
        .await
        .unwrap();
    assert_eq!(viewed.run_count, 0);
}

#[tokio::test]
async fn re_enabling_the_file_while_the_app_is_closed_recounts() {
    let fixture = Fixture::new(false).await;
    let mut limited = draft(vec![command("a1", "say hi", WhenUnmet::Skip)]);
    limited.settings.max_runs = Some(1);
    let task = fixture.service.create(limited).await.unwrap();
    fixture
        .service
        .trigger(&key(&task.id), schedule_trigger(), TriggerMode::Auto, None)
        .await
        .unwrap();
    fixture.settle(&task.id).await;
    assert!(!task_entries(&fixture.dir).await[0].enabled, "用完次数自动停用");

    // 软件关着时在外面改回启用，再打开软件
    fixture.forget(&task.id).await;
    fixture
        .edit_file(&task.id, |entry| entry.enabled = true)
        .await;
    fixture.reload().await;
    assert_eq!(fixture.run_count(&task.id).await, 0, "停用改成启用要重新计数");
    assert_eq!(
        fixture
            .service
            .trigger(&key(&task.id), schedule_trigger(), TriggerMode::Auto, None)
            .await
            .unwrap(),
        Accepted::Started
    );
    fixture.settle(&task.id).await;

    // 关着时改了总执行次数：也重新计数
    fixture.forget(&task.id).await;
    fixture
        .edit_file(&task.id, |entry| {
            entry.enabled = true;
            entry.settings.max_runs = Some(3);
        })
        .await;
    fixture.reload().await;
    assert_eq!(fixture.run_count(&task.id).await, 0);
}

/// 用完次数到真正停用之间（这时没拿锁），任务可能已经被改过：清零过、或者磁盘上是外面刚改的
/// 新规则，就不再按旧的决定停用。
#[tokio::test]
async fn disabling_after_max_runs_respects_later_changes() {
    let fixture = Fixture::new(false).await;
    let mut limited = draft(vec![command("a1", "say hi", WhenUnmet::Skip)]);
    limited.settings.max_runs = Some(1);
    let task = fixture.service.create(limited.clone()).await.unwrap();
    let task_key = key(&task.id);
    let counter = fixture.service.run_counter(&task_key);

    // 在软件里把次数改大了（清零）
    let epoch = counter.epoch();
    let mut raised = limited;
    raised.settings.max_runs = Some(5);
    fixture
        .service
        .update(SERVER, &task.id, raised, None)
        .await
        .unwrap();
    fixture.service.auto_disable(&task_key, epoch).await;
    assert!(task_entries(&fixture.dir).await[0].enabled);

    // 外面改大了次数、还没读到：先读到（清零）再判断，不停用
    let epoch = counter.epoch();
    fixture
        .edit_file(&task.id, |entry| entry.settings.max_runs = Some(9))
        .await;
    fixture.service.auto_disable(&task_key, epoch).await;
    let entries = task_entries(&fixture.dir).await;
    assert!(entries[0].enabled);
    assert_eq!(entries[0].settings.max_runs, Some(9));

    // 外面只改了名字：读到以后规则没变、次数还是用完的，照样停用，名字留着
    let epoch = counter.epoch();
    fixture
        .edit_file(&task.id, |entry| entry.name = "外面改的".into())
        .await;
    fixture.service.auto_disable(&task_key, epoch).await;
    let entries = task_entries(&fixture.dir).await;
    assert!(!entries[0].enabled);
    assert_eq!(entries[0].name, "外面改的");
}

/// 按开始执行的方式记一次（执行记录和次数一起写，见 `commit_start`），`epoch` 是开始时的清零代号。
async fn count_started(
    fixture: &Fixture,
    task_id: &str,
    counter: &Arc<super::RunCounter>,
    epoch: u64,
) {
    let database = sealantern_feature::server::open_instance_database(&fixture.dir)
        .await
        .unwrap();
    let run = super::engine::new_run(
        task_id,
        "任务",
        schedule_trigger(),
        super::engine::record_time(),
        false,
    );
    let count = super::engine::CountTicket { counter: counter.clone(), epoch };
    assert_eq!(
        fixture
            .service
            .commit_start(&database, &run, Some(&count))
            .await,
        super::engine::StartOutcome::Started
    );
}

/// 开始执行时内存里先加，数据库里的 +1 后到：中间清零过的话，这一次算清零之前的，不加到
/// 清零之后（不然重启后次数多一次，少跑一次）。
#[tokio::test]
async fn a_count_from_before_a_reset_is_not_added_after_it() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![command("a1", "say hi", WhenUnmet::Skip)]))
        .await
        .unwrap();
    let counter = fixture.service.run_counter(&key(&task.id));
    let started_at = counter.epoch();

    let mut limited = draft(vec![command("a1", "say hi", WhenUnmet::Skip)]);
    limited.settings.max_runs = Some(3);
    fixture
        .service
        .update(SERVER, &task.id, limited, None)
        .await
        .unwrap();
    count_started(&fixture, &task.id, &counter, started_at).await;
    assert_eq!(fixture.run_count(&task.id).await, 0);

    // 清零之后开始的照常算
    count_started(&fixture, &task.id, &counter, counter.epoch()).await;
    assert_eq!(fixture.run_count(&task.id).await, 1);
}

/// 在软件里删除后，万一还有没写进数据库的 +1，也不会把删掉的计数重新建出来；
/// 这个任务的计数器也收掉，不会越删越多。
#[tokio::test]
async fn a_late_count_does_not_bring_back_a_deleted_task() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![command("a1", "say hi", WhenUnmet::Skip)]))
        .await
        .unwrap();
    fixture
        .service
        .trigger(&key(&task.id), schedule_trigger(), TriggerMode::Auto, None)
        .await
        .unwrap();
    // 触发返回时这一次已经记上了
    assert_eq!(fixture.run_count(&task.id).await, 1);
    fixture.settle(&task.id).await;

    let counter = fixture.service.run_counter(&key(&task.id));
    let started_at = counter.epoch();
    fixture
        .service
        .delete(SERVER, &task.id, None)
        .await
        .unwrap();
    assert!(
        !fixture
            .service
            .run_counters
            .lock()
            .unwrap()
            .contains_key(&key(&task.id))
    );
    count_started(&fixture, &task.id, &counter, started_at).await;
    let database = sealantern_feature::server::open_instance_database(&fixture.dir)
        .await
        .unwrap();
    assert_eq!(
        sealantern_feature::server::automation::store::counters(&database, &task.id)
            .await
            .unwrap(),
        sealantern_feature::server::automation::TaskCounters::default()
    );
}

#[tokio::test]
async fn a_task_file_put_back_keeps_its_count_unless_it_was_re_enabled() {
    let fixture = Fixture::new(false).await;
    let mut limited = draft(vec![command("a1", "say hi", WhenUnmet::Skip)]);
    limited.settings.max_runs = Some(5);
    let task = fixture.service.create(limited).await.unwrap();
    fixture
        .service
        .trigger(&key(&task.id), schedule_trigger(), TriggerMode::Auto, None)
        .await
        .unwrap();
    fixture.settle(&task.id).await;
    fixture.reload().await;
    assert_eq!(fixture.run_count(&task.id).await, 1);

    let path = fixture
        .service
        .runtime
        .lock()
        .await
        .tasks
        .get(&key(&task.id))
        .unwrap()
        .file
        .path
        .clone();
    /// 把任务文件移走（读一次，任务不见了），再放回 `text`（再读一次）。
    async fn move_away_and_back(fixture: &Fixture, task_id: &str, path: &Path, text: String) {
        std::fs::remove_file(path).unwrap();
        fixture.reload().await;
        assert_eq!(fixture.service.get(SERVER, task_id).await.unwrap(), None);
        std::fs::write(path, text).unwrap();
        fixture.reload().await;
    }

    // 启用着移走又放回：同一个任务，次数接着算
    let text = std::fs::read_to_string(&path).unwrap();
    move_away_and_back(&fixture, &task.id, &path, text).await;
    assert_eq!(fixture.run_count(&task.id).await, 1);

    // 停用着移走、放回来的是停用的：也不清零
    fixture
        .service
        .set_enabled(SERVER, &task.id, false)
        .await
        .unwrap();
    let disabled = std::fs::read_to_string(&path).unwrap();
    move_away_and_back(&fixture, &task.id, &path, disabled.clone()).await;
    assert_eq!(fixture.run_count(&task.id).await, 1);

    // 停用着移走、放回来时改成了启用：和在软件里重新启用一样清零
    let enabled = disabled.replace("enabled: false\n", "");
    assert_ne!(enabled, disabled);
    move_away_and_back(&fixture, &task.id, &path, enabled).await;
    assert!(
        fixture
            .service
            .get(SERVER, &task.id)
            .await
            .unwrap()
            .unwrap()
            .draft
            .enabled
    );
    assert_eq!(fixture.run_count(&task.id).await, 0);
}

#[tokio::test]
async fn changing_catch_up_drops_the_missed_times_being_computed() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![command("a1", "say hi", WhenUnmet::Skip)]))
        .await
        .unwrap();
    /// 标成后台正在推算错过的时间点，返回下次时间。
    async fn start_computing(
        fixture: &Fixture,
        task_id: &str,
        flag: &Arc<AtomicBool>,
    ) -> Option<chrono::DateTime<chrono::Utc>> {
        let mut runtime = fixture.service.runtime.lock().await;
        let slot = runtime.tasks.get_mut(&key(task_id)).unwrap();
        slot.computing = Some(flag.clone());
        slot.next_due
    }
    /// 还在推算吗，下次时间。
    async fn state(
        fixture: &Fixture,
        task_id: &str,
    ) -> (bool, Option<chrono::DateTime<chrono::Utc>>) {
        let runtime = fixture.service.runtime.lock().await;
        let slot = runtime.tasks.get(&key(task_id)).unwrap();
        (slot.computing.is_some(), slot.next_due)
    }

    // 只改名：推算照常用
    let flag = Arc::new(AtomicBool::new(false));
    let next_due = start_computing(&fixture, &task.id, &flag).await;
    let mut renamed = draft(vec![command("a1", "say hi", WhenUnmet::Skip)]);
    renamed.name = "新名字".into();
    fixture
        .service
        .update(SERVER, &task.id, renamed.clone(), None)
        .await
        .unwrap();
    assert!(!flag.load(Ordering::Relaxed));
    assert_eq!(state(&fixture, &task.id).await, (true, next_due));

    // 打开补跑、改补跑次数：按旧设置算的不用了，下次时间不动，下一秒从原来的地方重算
    let mut caught_up = renamed;
    caught_up.settings.catch_up = true;
    caught_up.settings.catch_up_limit = 3;
    fixture
        .service
        .update(SERVER, &task.id, caught_up.clone(), None)
        .await
        .unwrap();
    assert!(flag.load(Ordering::Relaxed));
    assert_eq!(state(&fixture, &task.id).await, (false, next_due));

    let flag = Arc::new(AtomicBool::new(false));
    start_computing(&fixture, &task.id, &flag).await;
    caught_up.settings.catch_up_limit = 5;
    fixture
        .service
        .update(SERVER, &task.id, caught_up, None)
        .await
        .unwrap();
    assert!(flag.load(Ordering::Relaxed));
    assert_eq!(state(&fixture, &task.id).await, (false, next_due));
}

#[tokio::test]
async fn start_waits_for_the_ready_line() {
    let fixture = Fixture::new(true).await;
    let task = fixture
        .service
        .create(draft(vec![
            AutomationAction::Start {
                id: "s".into(),
                wait_ready: true,
                timeout_seconds: 10,
                when_unmet: WhenUnmet::Fail,
            },
            command("a2", "say ready", WhenUnmet::Fail),
        ]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.settle(&task.id).await;

    let run = fixture.only_run(&task.id).await;
    assert_eq!(run.status, RunStatus::Succeeded, "{run:?}");
    assert_eq!(run.steps[0].message.as_ref().unwrap().code, "ready_in");
    assert_eq!(fixture.host().commands(), vec!["say ready"]);
}

#[tokio::test]
async fn end_action_finishes_the_run_early() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let task = fixture
        .service
        .create(draft(vec![
            AutomationAction::End { id: "e".into(), success: false },
            command("a2", "say never", WhenUnmet::Fail),
        ]))
        .await
        .unwrap();
    let mut notices = fixture.notices();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.settle(&task.id).await;

    let run = fixture.only_run(&task.id).await;
    assert_eq!(run.status, RunStatus::Failed);
    assert_eq!(run.error.unwrap().message.code, "ended_as_failed");
    assert!(fixture.host().commands().is_empty());
    assert!(matches!(notices.try_recv(), Ok(AutomationNotice::Failed { .. })));
}

#[tokio::test]
async fn deleted_tasks_keep_their_records() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let task = fixture
        .service
        .create(draft(vec![command("a1", "say hi", WhenUnmet::Skip)]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.settle(&task.id).await;
    let run_id = fixture.only_run(&task.id).await.id;

    fixture
        .service
        .delete(SERVER, &task.id, None)
        .await
        .unwrap();
    let run = fixture
        .service
        .get_run(SERVER, &run_id)
        .await
        .unwrap()
        .unwrap();
    assert!(run.task_deleted);
    assert_eq!(fixture.service.get(SERVER, &task.id).await.unwrap(), None);
}

#[tokio::test]
async fn a_task_being_deleted_accepts_no_triggers() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let task = fixture
        .service
        .create(draft(vec![command("a1", "say hi", WhenUnmet::Skip)]))
        .await
        .unwrap();
    // 删除时写文件期间的状态
    fixture
        .service
        .runtime
        .lock()
        .await
        .tasks
        .get_mut(&key(&task.id))
        .unwrap()
        .deleting = true;

    assert_eq!(
        fixture.service.run_now(SERVER, &task.id).await,
        Err(AutomationServiceError::TaskNotFound)
    );
    assert_eq!(
        fixture
            .service
            .trigger(&key(&task.id), schedule_trigger(), TriggerMode::Auto, None)
            .await,
        Err(AutomationServiceError::TaskNotFound)
    );
    assert!(fixture.host().commands().is_empty());
}

#[tokio::test]
async fn deleting_a_task_changed_outside_keeps_the_file() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![command("a1", "say hi", WhenUnmet::Skip)]))
        .await
        .unwrap();
    // 软件外面刚改过文件，还没重新读到
    let path = fixture
        .service
        .runtime
        .lock()
        .await
        .tasks
        .get(&key(&task.id))
        .unwrap()
        .file
        .path
        .clone();
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, format!("{text}\n# 外面加的一行\n")).unwrap();

    assert_eq!(
        fixture.service.delete(SERVER, &task.id, None).await,
        Err(AutomationServiceError::FileChanged)
    );
    assert!(path.exists(), "外面改过的文件不能删");
    // 已经按文件现在的内容重新读过：再删就删了
    fixture
        .service
        .delete(SERVER, &task.id, None)
        .await
        .unwrap();
    assert!(!path.exists());
}

/// 删除绑定确认时看到的版本：之后文件在外面改过，不管软件已经读到（列表可能已经刷新）还是
/// 还没读到，都不删；同一个确认框再点一次也不删。按现在的版本重新确认才删。
#[tokio::test]
async fn deleting_checks_the_version_seen_when_confirming() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![command("a1", "say hi", WhenUnmet::Skip)]))
        .await
        .unwrap();
    let seen = task.revision.clone();

    // 外面改名，软件已经重新读到：第一次、第二次都不删
    fixture
        .edit_file(&task.id, |entry| entry.name = "外面改的".into())
        .await;
    fixture.reload().await;
    for _ in 0..2 {
        assert_eq!(
            fixture.service.delete(SERVER, &task.id, Some(&seen)).await,
            Err(AutomationServiceError::FileChanged)
        );
        // 改名后文件名也跟着变了：按任务看还在
        assert!(
            task_entries(&fixture.dir)
                .await
                .iter()
                .any(|entry| entry.id == task.id)
        );
    }
    let path = fixture
        .service
        .runtime
        .lock()
        .await
        .tasks
        .get(&key(&task.id))
        .unwrap()
        .file
        .path
        .clone();

    // 外面同 ID 改了内容、软件还没读到：带着刚看到的版本也不删
    let now = fixture
        .service
        .get(SERVER, &task.id)
        .await
        .unwrap()
        .unwrap()
        .revision;
    fixture
        .edit_file(&task.id, |entry| entry.settings.max_runs = Some(7))
        .await;
    assert_eq!(
        fixture.service.delete(SERVER, &task.id, Some(&now)).await,
        Err(AutomationServiceError::FileChanged)
    );
    assert!(path.exists());

    // 按现在的版本重新确认：删了
    let now = fixture
        .service
        .get(SERVER, &task.id)
        .await
        .unwrap()
        .unwrap()
        .revision;
    fixture
        .service
        .delete(SERVER, &task.id, Some(&now))
        .await
        .unwrap();
    assert!(!path.exists());

    // 外面换成了别的任务（另一个 ID）、软件已经读到：原来那个不在了，新的留着
    let other = fixture
        .service
        .create(draft(vec![command("a1", "say hi", WhenUnmet::Skip)]))
        .await
        .unwrap();
    let other_path = fixture
        .service
        .runtime
        .lock()
        .await
        .tasks
        .get(&key(&other.id))
        .unwrap()
        .file
        .path
        .clone();
    let text = std::fs::read_to_string(&other_path).unwrap();
    std::fs::write(&other_path, text.replace(&other.id, "replaced-outside")).unwrap();
    fixture.reload().await;
    assert_eq!(
        fixture
            .service
            .delete(SERVER, &other.id, Some(&other.revision))
            .await,
        Err(AutomationServiceError::TaskNotFound)
    );
    assert!(other_path.exists());
    assert!(
        fixture
            .service
            .get(SERVER, "replaced-outside")
            .await
            .unwrap()
            .is_some()
    );
}

/// 删除时文件已经不在原来的地方了（删了、移走了）：什么都不删，重新读一遍，告诉页面任务
/// 已经不在了；读不出来（没权限）时不知道文件现在是什么，不删。
#[tokio::test]
async fn deleting_checks_why_the_file_cannot_be_read() {
    let fixture = Fixture::new(false).await;
    async fn create(fixture: &Fixture) -> String {
        fixture
            .service
            .create(draft(vec![command("a1", "say hi", WhenUnmet::Skip)]))
            .await
            .unwrap()
            .id
    }
    async fn path_of(fixture: &Fixture, task_id: &str) -> PathBuf {
        fixture
            .service
            .runtime
            .lock()
            .await
            .tasks
            .get(&key(task_id))
            .unwrap()
            .file
            .path
            .clone()
    }

    let gone = create(&fixture).await;
    std::fs::remove_file(path_of(&fixture, &gone).await).unwrap();
    assert_eq!(
        fixture.service.delete(SERVER, &gone, None).await,
        Err(AutomationServiceError::TaskNotFound)
    );
    assert_eq!(fixture.service.get(SERVER, &gone).await.unwrap(), None);

    // 移走（改了名字）：新的位置上的文件不删，任务还在，让页面刷新后重新确认
    let moved = create(&fixture).await;
    let from = path_of(&fixture, &moved).await;
    let to = from.with_file_name("移走了.yaml");
    std::fs::rename(&from, &to).unwrap();
    assert_eq!(
        fixture.service.delete(SERVER, &moved, None).await,
        Err(AutomationServiceError::FileChanged)
    );
    assert!(to.exists());
    assert!(fixture.service.get(SERVER, &moved).await.unwrap().is_some());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let locked = create(&fixture).await;
        let path = path_of(&fixture, &locked).await;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        let result = fixture.service.delete(SERVER, &locked, None).await;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(result, Err(AutomationServiceError::StorageFailed));
        assert!(path.exists(), "读不出来的文件不删");
        // 不是删到一半：还能照常触发
        assert!(
            !fixture
                .service
                .runtime
                .lock()
                .await
                .tasks
                .get(&key(&locked))
                .unwrap()
                .deleting
        );
    }
}

/// 删除到一半软件退出、暂存的文件放不回去（原处已经有了文件）：不覆盖、不改名，留在应用的
/// 暂存文件夹里，任务列表里列成文件问题，写明在哪。放得回去的照常放回、读进来。
#[tokio::test]
async fn task_files_left_aside_by_an_interrupted_delete_are_reported() {
    let fixture = Fixture::new(false).await;
    let tasks = task_store::tasks_dir(&fixture.dir);
    let removing = fixture.dir.join(".sealantern/automation/removing");
    std::fs::create_dir_all(&tasks).unwrap();
    std::fs::create_dir_all(&removing).unwrap();
    let task = fixture
        .service
        .create(draft(vec![say("a", "hi")]))
        .await
        .unwrap();
    let path = std::fs::read_dir(&tasks)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let name = path.file_name().unwrap().to_string_lossy().into_owned();
    // 一份放得回去（原处没有了），一份放不回去（原处还在）
    std::fs::rename(&path, removing.join(format!("{name}.0badf00d"))).unwrap();
    std::fs::write(removing.join("other.yaml.12345678"), "x").unwrap();
    std::fs::write(tasks.join("other.yaml"), "version: 1\nid: other\nname: 别的\n").unwrap();
    let problems = fixture.service.file_problems(SERVER).await.unwrap();
    assert!(path.exists(), "放得回去的放回去了");
    assert!(
        fixture
            .service
            .get(SERVER, &task.id)
            .await
            .unwrap()
            .is_some()
    );
    let left: Vec<_> = problems
        .iter()
        .filter(|problem| problem.message.code == "file_left_after_delete")
        .collect();
    assert_eq!(left.len(), 1, "{problems:#?}");
    assert!(left[0].message.params["path"].ends_with("other.yaml.12345678"));
    assert!(removing.join("other.yaml.12345678").exists());
}

/// 手写的文件没超过上限就照常能用；在软件里改写（这里是停用，多写一行）后会超过的不写，
/// 说清楚是太大了，原来的文件不变。
#[tokio::test]
async fn rewriting_a_file_beyond_the_size_limit_keeps_the_original() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![command("a1", "say hi", WhenUnmet::Skip)]))
        .await
        .unwrap();
    // 总执行次数 1：后面还要看用完时自动停用写不进去的情况
    let set_text = |text: String| {
        move |entry: &mut AutomationTaskEntry| {
            entry.settings.max_runs = Some(1);
            if let AutomationAction::Command { text: old, .. } = &mut entry.actions[0] {
                *old = text;
            }
        }
    };
    let path = |fixture: &Fixture| {
        std::fs::read_dir(task_store::tasks_dir(&fixture.dir))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.extension().is_some_and(|ext| ext == "yaml"))
            .unwrap()
    };
    // 先量出一个字的长度，再补到离上限只差 5 个字节
    fixture.edit_file(&task.id, set_text("x".into())).await;
    let one = std::fs::metadata(path(&fixture)).unwrap().len();
    let limit = task_store::FILE_MAX_BYTES;
    let filler = "x".repeat(usize::try_from(limit - 5 - one + 1).unwrap());
    fixture.edit_file(&task.id, set_text(filler)).await;
    let before = std::fs::read(path(&fixture)).unwrap();
    assert_eq!(before.len() as u64, limit - 5);
    fixture.reload().await;
    assert!(
        fixture
            .service
            .get(SERVER, &task.id)
            .await
            .unwrap()
            .is_some(),
        "没超过上限照常能用"
    );

    assert_eq!(
        fixture.service.set_enabled(SERVER, &task.id, false).await,
        Err(AutomationServiceError::TaskTooLarge)
    );
    assert_eq!(std::fs::read(path(&fixture)).unwrap(), before);
    assert!(
        fixture
            .service
            .get(SERVER, &task.id)
            .await
            .unwrap()
            .unwrap()
            .draft
            .enabled
    );

    // 用完次数自动停用也写不进去：内存里和文件一样还是启用，重新读文件不当成改回了启用，
    // 次数不清零，之后的自动触发照样忽略
    let task_key = key(&task.id);
    let accepted = fixture
        .service
        .trigger(&task_key, schedule_trigger(), TriggerMode::Auto, None)
        .await;
    assert_eq!(accepted.unwrap(), Accepted::Started);
    fixture.settle(&task.id).await;
    assert_eq!(std::fs::read(path(&fixture)).unwrap(), before);
    fixture.reload().await;
    assert_eq!(fixture.run_count(&task.id).await, 1);
    let accepted = fixture
        .service
        .trigger(&task_key, schedule_trigger(), TriggerMode::Auto, None)
        .await;
    assert_eq!(accepted.unwrap(), Accepted::Ignored);
}

#[tokio::test]
async fn a_full_reload_that_finds_outside_changes_tells_the_page() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![command("a1", "say hi", WhenUnmet::Skip)]))
        .await
        .unwrap();
    fixture.service.reload_all().await.unwrap();
    let mut changes = fixture.service.subscribe_changes();

    // 外面改了文件，先被定时的完整重读读到（不是每两秒的检查）
    fixture
        .edit_file(&task.id, |entry| entry.name = "外面改的".into())
        .await;
    fixture.service.reload_all().await.unwrap();
    let change = changes.try_recv().expect("读到变化要通知");
    assert_eq!((change.server_id.as_str(), change.task_id.as_str()), (SERVER, ""));

    // 之后每两秒的检查看到的已经是新的：不再通知；没变化的完整重读也不通知
    fixture.service.check_files().await;
    fixture.service.reload_all().await.unwrap();
    assert!(changes.try_recv().is_err());
}

#[tokio::test]
async fn an_update_after_a_reload_still_renames_and_recounts() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let task = fixture
        .service
        .create(draft(vec![command("a1", "say hi", WhenUnmet::Skip)]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.settle(&task.id).await;
    let run_id = fixture.only_run(&task.id).await.id;

    let mut changed = draft(vec![command("a1", "say hi", WhenUnmet::Skip)]);
    changed.name = "新名字".into();
    changed.settings.max_runs = Some(5);
    // 写文件之后、比较之前碰上定时重读：内存里已经是改过的
    fixture
        .service
        .runtime
        .lock()
        .await
        .tasks
        .get_mut(&key(&task.id))
        .unwrap()
        .entry = AutomationTaskEntry::from_draft(task.id.clone(), changed.clone());

    let viewed = fixture
        .service
        .update(SERVER, &task.id, changed, None)
        .await
        .unwrap();
    assert_eq!(viewed.run_count, 0, "改了总执行次数要重新计数");
    let run = fixture
        .service
        .get_run(SERVER, &run_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(run.task_name, "新名字");
}

#[tokio::test]
async fn unfinished_runs_are_marked_interrupted_on_recovery() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![wait("w", 3600)]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.first_step_started(&task.id).await;

    // 模拟软件退出后重新启动：新的服务读同一份数据
    let instance = fixture.service.instance.clone();
    let restarted =
        CoreAutomationService::new(instance, FakeHost::new(false), HostCapabilities::DESKTOP);
    restarted.recover().await;
    // 标完中断再读入任务
    assert!(
        restarted
            .runtime
            .lock()
            .await
            .tasks
            .contains_key(&key(&task.id))
    );
    let page = restarted
        .task_runs(SERVER, &task.id, None, 10)
        .await
        .unwrap();
    assert_eq!(page.runs.len(), 1);
    assert_eq!(page.runs[0].status, RunStatus::Interrupted);
    assert_eq!(page.runs[0].error.as_ref().unwrap().message.code, "interrupted");

    fixture.cancel_current(&task.id).await;
    fixture.settle(&task.id).await;
}

#[tokio::test]
async fn log_events_trigger_tasks_with_variables() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let mut join = matcher(AutomationEventKind::PlayerJoin);
    join.players = vec!["steve".into()];
    let task = fixture
        .service
        .create(on_event(join, vec![command("a1", "say 欢迎 {player}", WhenUnmet::Fail)]))
        .await
        .unwrap();
    let _stop = fixture.dispatch().await;

    fixture
        .host()
        .print("\x1b[0m[20:14:02 INFO]: Alex joined the game");
    fixture
        .host()
        .print("[20:14:03 INFO]: <Alex> Steve joined the game");
    // 测试服是 paper，原版格式的行前缀对不上，不算
    fixture
        .host()
        .print("[20:14:04] [Server thread/INFO]: Alex joined the game");
    fixture
        .host()
        .print("[20:14:05 INFO]: Steve joined the game");

    let runs = fixture.runs(&task.id, 1).await;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].trigger.kind, RunTriggerKind::Event);
    assert_eq!(runs[0].trigger.event, Some(AutomationEventKind::PlayerJoin));
    assert_eq!(runs[0].trigger.variables["player"], "Steve");
    assert_eq!(fixture.host().commands(), vec!["say 欢迎 Steve"]);
}

#[tokio::test]
async fn state_events_trigger_tasks() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(on_event(
            matcher(AutomationEventKind::ServerCrashed),
            vec![AutomationAction::Start {
                id: "s".into(),
                wait_ready: false,
                timeout_seconds: 60,
                when_unmet: WhenUnmet::Skip,
            }],
        ))
        .await
        .unwrap();
    let _stop = fixture.dispatch().await;

    fixture.host().change(ServerLifecycleKind::Stopped);
    fixture
        .host()
        .change(ServerLifecycleKind::Crashed { exit_code: Some(1) });

    let runs = fixture.runs(&task.id, 1).await;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].trigger.event, Some(AutomationEventKind::ServerCrashed));
    assert_eq!(runs[0].trigger.variables["exit_code"], "1");
    assert_eq!(fixture.host().calls(), vec!["start"]);
}

#[tokio::test]
async fn listen_after_a_command_catches_the_immediate_reply() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    fixture
        .host()
        .reply("list", "[12:00:00 INFO]: There are 3 of a max of 20 players online: a, b, c");
    let task = fixture
        .service
        .create(draft(vec![
            command("a1", "list", WhenUnmet::Fail),
            listen(
                custom(r"^There are (?<count>\d+) of"),
                5,
                vec![command("m1", "say 在线 {count}", WhenUnmet::Fail)],
                vec![command("t1", "say 超时", WhenUnmet::Fail)],
            ),
            command("a3", "say 结束 {count}", WhenUnmet::Fail),
        ]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.settle(&task.id).await;

    // 分支里的变量出了分支就不能用
    assert_eq!(fixture.host().commands(), vec!["list", "say 在线 3", "say 结束 {count}"]);
    let run = fixture.only_run(&task.id).await;
    assert_eq!(run.status, RunStatus::Succeeded, "{run:?}");
    // 从上往下连续编号：超时分支（第 4 步）没走，监听之后的那一步是第 5 步
    let numbers: Vec<_> = run.steps.iter().map(|step| step.number).collect();
    assert_eq!(numbers, vec![1, 2, 3, 5]);
    assert_eq!(run.steps[1].message.as_ref().unwrap().code, "listen_matched");
}

#[tokio::test]
async fn listen_timeout_runs_the_timeout_branch() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let task = fixture
        .service
        .create(draft(vec![listen(
            matcher(AutomationEventKind::ServerStopped),
            1,
            vec![command("m1", "say 停了", WhenUnmet::Fail)],
            vec![AutomationAction::End { id: "e".into(), success: false }],
        )]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.settle(&task.id).await;

    let run = fixture.only_run(&task.id).await;
    assert_eq!(run.status, RunStatus::Failed);
    assert_eq!(run.steps[0].message.as_ref().unwrap().code, "listen_timeout");
    // 监听第 1 步，成功分支第 2 步，超时分支的「结束」是第 3 步
    assert_eq!(run.error.unwrap().step, Some(3));
    assert!(fixture.host().commands().is_empty());
}

#[tokio::test]
async fn recordings_copy_console_output_into_the_run() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    fixture
        .host()
        .reply("list", "[12:00:00 INFO]: There are 0 of a max of 20 players online:");
    fixture.host().reply("tps", "[12:00:01 INFO]: TPS: 20.0");
    let task = fixture
        .service
        .create(draft(vec![
            AutomationAction::RecordStop { id: "r0".into() },
            AutomationAction::RecordStart { id: "r1".into() },
            AutomationAction::RecordStart { id: "r1b".into() },
            command("a1", "list", WhenUnmet::Fail),
            AutomationAction::RecordStop { id: "r2".into() },
            command("a2", "say 不记录", WhenUnmet::Fail),
            AutomationAction::RecordStart { id: "r3".into() },
            command("a3", "tps", WhenUnmet::Fail),
        ]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.settle(&task.id).await;

    let run = fixture.only_run(&task.id).await;
    assert_eq!(run.status, RunStatus::Succeeded, "{run:?}");
    assert_eq!(run.steps[0].message.as_ref().unwrap().code, "record_not_active");
    // 已经在记录时再「开始记录」不做任何事，不会多出一段
    assert_eq!(run.steps[2].message.as_ref().unwrap().code, "record_already_active");
    // 和控制台一样全记：服务器的输出和软件的说明行（发送命令的那一行）都在
    assert_eq!(run.recordings.len(), 2, "{:?}", run.recordings);
    for (recording, command, reply) in [
        (
            &run.recordings[0],
            "list",
            "[12:00:00 INFO]: There are 0 of a max of 20 players online:",
        ),
        (&run.recordings[1], "tps", "[12:00:01 INFO]: TPS: 20.0"),
    ] {
        assert!(recording.iter().any(|line| line == reply), "{recording:?}");
        assert!(
            recording
                .iter()
                .any(|line| line != reply && line.contains(command)),
            "{recording:?}"
        );
        assert!(!recording.iter().any(|line| line.contains("不记录")), "{recording:?}");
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

#[tokio::test]
async fn cancel_is_refused_while_the_last_step_cannot_be_stopped() {
    let fixture = Fixture::new(false).await;
    fixture
        .host()
        .backup_waits
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let task = fixture
        .service
        .create(draft(vec![
            AutomationAction::SetVariable {
                id: "v".into(),
                name: "x".into(),
                value: "1".into(),
            },
            backup(BackupWhenRunning::Fail),
        ]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    // 最后一步的备份做到一半：取消没有作用，不接受
    let run_id = wait_cancellable(&fixture, &task.id, false).await;
    assert_eq!(
        fixture.service.cancel(SERVER, &task.id, &run_id).await,
        Err(AutomationServiceError::NotCancellable)
    );
    fixture.host().backup_release.notify_one();
    fixture.settle(&task.id).await;
    assert_eq!(fixture.only_run(&task.id).await.status, RunStatus::Succeeded);
}

#[tokio::test]
async fn cancel_during_an_unstoppable_step_stops_before_the_next_one() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(false);
    fixture
        .host()
        .backup_waits
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let task = fixture
        .service
        .create(draft(vec![
            repeat("loop", "2", None, vec![backup(BackupWhenRunning::Fail)], vec![]),
            say("after", "后"),
        ]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    // 后面还有步骤（下一轮、循环后的一步）：备份中照样能取消，做完这一步就停
    let mut run_id = String::new();
    for _ in 0..500 {
        let tasks = fixture.service.list(SERVER).await.unwrap();
        if let Some(running) = tasks
            .iter()
            .find(|item| item.id == task.id)
            .and_then(|item| item.running.as_ref())
            .filter(|running| matches!(running.action, AutomationAction::Backup { .. }))
        {
            run_id = running.run_id.clone();
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // 等它走进备份里停住
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(wait_cancellable(&fixture, &task.id, true).await, run_id);
    fixture
        .service
        .cancel(SERVER, &task.id, &run_id)
        .await
        .unwrap();
    fixture.host().backup_release.notify_one();
    fixture.settle(&task.id).await;
    let run = fixture.only_run(&task.id).await;
    assert_eq!(run.status, RunStatus::Cancelled);
    assert_eq!(fixture.host().calls(), vec!["backup"]);
    assert!(fixture.host().commands().is_empty());
}

#[tokio::test]
async fn backup_follows_the_running_option() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![backup(BackupWhenRunning::Fail)]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.settle(&task.id).await;
    let run = fixture.only_run(&task.id).await;
    assert_eq!(run.status, RunStatus::Succeeded);
    assert_eq!(run.steps[0].message.as_ref().unwrap().code, "backup_done");

    fixture.host().set_running(true);
    for (when_running, status, code) in [
        (BackupWhenRunning::Skip, RunStatus::SucceededWithSkips, "server_running"),
        (BackupWhenRunning::Fail, RunStatus::Failed, "server_running"),
        (BackupWhenRunning::StopAndResume, RunStatus::Succeeded, "backup_done_resumed"),
    ] {
        let task = fixture
            .service
            .create(draft(vec![backup(when_running)]))
            .await
            .unwrap();
        fixture.service.run_now(SERVER, &task.id).await.unwrap();
        fixture.settle(&task.id).await;
        let run = fixture.only_run(&task.id).await;
        assert_eq!(run.status, status, "{when_running:?}");
        assert_eq!(run.steps[0].message.as_ref().unwrap().code, code);
    }
    assert_eq!(fixture.host().calls(), vec!["backup", "stop", "backup", "start"]);
}

/// 「停止服务器」后面紧跟着等「服务器已停止」：监听只算上一步结束之后的事，但「服务器停止」
/// 是状态，开始监听时已经停了就直接算满足。
#[tokio::test]
async fn a_listen_for_a_state_the_server_is_already_in_passes_at_once() {
    let stopped = AutomationAction::Listen {
        id: "l".into(),
        matcher: matcher(AutomationEventKind::ServerStopped),
        timeout_seconds: 2,
        on_match: vec![set("ok", "x", "1")],
        on_timeout: vec![],
    };
    let stop = AutomationAction::Stop {
        id: "s".into(),
        force_after_seconds: None,
        when_unmet: WhenUnmet::Fail,
    };
    // 监听只算上一步结束之后的事；「服务器停止」是状态，停止那一步做完时已经停了，直接通过
    let (_fixture, run) = run_once(vec![stop, stopped]).await;
    assert_eq!(run.status, RunStatus::Succeeded);
    assert_eq!(run.steps[1].message.as_ref().unwrap().code, "listen_already");
}

#[tokio::test]
async fn a_listen_for_server_ready_passes_when_this_start_was_already_ready() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let _stop = fixture.dispatch().await;
    fixture
        .host()
        .print("[12:00:00 INFO]: Done (2.5s)! For help, type \"help\"");
    for _ in 0..200 {
        if fixture.service.ready_state(SERVER).is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let ready = AutomationAction::Listen {
        id: "l".into(),
        matcher: matcher(AutomationEventKind::ServerReady),
        timeout_seconds: 2,
        on_match: vec![say("ok", "{seconds}")],
        on_timeout: vec![],
    };
    let task = fixture.service.create(draft(vec![ready])).await.unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.settle(&task.id).await;
    let run = fixture.only_run(&task.id).await;
    assert_eq!(run.steps[0].message.as_ref().unwrap().code, "listen_already");
    assert_eq!(fixture.host().commands(), vec!["say 2.5"]);
}

/// 认得出格式（Paper）时：服务器改过 log4j 前缀、套不上格式的行也认得出启动完成；
/// 同一次启动只触发一次。
#[tokio::test]
async fn server_ready_fires_once_per_start_even_with_a_changed_prefix() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let task = fixture
        .service
        .create(on_event(
            matcher(AutomationEventKind::ServerReady),
            vec![command("a1", "say ready {seconds}", WhenUnmet::Fail)],
        ))
        .await
        .unwrap();
    let _stop = fixture.dispatch().await;
    fixture
        .host()
        .print("2026-12-16 12:00:00 | Done (4.0s)! For help, type \"help\"");
    for _ in 0..200 {
        if !fixture.host().commands().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    fixture.settle(&task.id).await;
    fixture
        .host()
        .print("2026-12-16 12:00:05 | Done (4.0s)! For help, type \"help\"");
    tokio::time::sleep(Duration::from_millis(100)).await;
    fixture.settle(&task.id).await;
    assert_eq!(fixture.host().commands(), vec!["say ready 4.0"]);
}

/// 启动得快：这次的启动完成先于「已启动」处理到（两条广播，先后不一定）。启动完成照样算
/// 这次的：「已启动」晚到不清掉它，之后的监听马上满足，同一次启动再出现 Done 也不再触发。
#[tokio::test]
async fn a_ready_line_before_the_started_event_still_counts_for_this_start() {
    for gap in [0, 30] {
        let fixture = Fixture::new(false).await;
        fixture
            .service
            .create(on_event(
                matcher(AutomationEventKind::ServerReady),
                vec![say("r", "ready {seconds}")],
            ))
            .await
            .unwrap();
        let _stop = fixture.dispatch().await;
        fixture.host().set_running(true);
        fixture
            .host()
            .print("[12:00:00 INFO]: Done (1.5s)! For help, type \"help\"");
        tokio::time::sleep(Duration::from_millis(gap)).await;
        fixture.host().change(ServerLifecycleKind::Started);
        for _ in 0..200 {
            if !fixture.host().commands().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(fixture.service.ready_state(SERVER).as_deref(), Some("1.5"));

        let ready = AutomationAction::Listen {
            id: "l".into(),
            matcher: matcher(AutomationEventKind::ServerReady),
            timeout_seconds: 1,
            on_match: vec![],
            on_timeout: vec![],
        };
        let task = fixture.service.create(draft(vec![ready])).await.unwrap();
        fixture.service.run_now(SERVER, &task.id).await.unwrap();
        fixture.settle(&task.id).await;
        let run = fixture.only_run(&task.id).await;
        assert_eq!(run.steps[0].message.as_ref().unwrap().code, "listen_already");

        fixture
            .host()
            .print("[12:00:09 INFO]: Done (1.5s)! For help, type \"help\"");
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(fixture.host().commands(), vec!["say ready 1.5"], "gap {gap}");
    }
}

/// 重启时旧进程的输出晚到（停止事件之后、新进程的启动事件前后）：不算新进程启动完成，
/// 新进程自己的启动完成照常触发一次。
#[tokio::test]
async fn output_of_the_previous_process_is_not_this_start() {
    let fixture = Fixture::new(false).await;
    fixture
        .service
        .create(on_event(
            matcher(AutomationEventKind::ServerReady),
            vec![say("r", "ready {seconds}")],
        ))
        .await
        .unwrap();
    let _stop = fixture.dispatch().await;
    fixture.host().set_running(true);
    fixture.host().change(ServerLifecycleKind::Started);
    fixture
        .host()
        .print("[12:00:00 INFO]: Done (1.5s)! For help, type \"help\"");
    tokio::time::sleep(Duration::from_millis(200)).await;
    let old = fixture.host().last_run();

    // 旧进程停了，它的 Done 晚到
    fixture.host().set_running(false);
    fixture.host().change(ServerLifecycleKind::Stopped);
    fixture
        .host()
        .print_from(old, "[12:05:00 INFO]: Done (9.9s)! For help, type \"help\"");
    // 新进程起来了，旧进程又晚到一行
    fixture.host().set_running(true);
    fixture.host().change(ServerLifecycleKind::Started);
    fixture
        .host()
        .print_from(old, "[12:05:01 INFO]: Done (9.9s)! For help, type \"help\"");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(fixture.service.ready_state(SERVER), None);
    assert_eq!(fixture.host().commands(), vec!["say ready 1.5"]);

    fixture
        .host()
        .print("[12:06:00 INFO]: Done (3.0s)! For help, type \"help\"");
    for _ in 0..200 {
        if fixture.host().commands().len() > 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(fixture.host().commands(), vec!["say ready 1.5", "say ready 3.0"]);
    assert_eq!(fixture.service.ready_state(SERVER).as_deref(), Some("3.0"));
}

/// 连着启动两次、事件处理积压：新进程的启动完成先处理到，前一次启动的「已启动」后处理到，
/// 不清掉新进程的启动完成（不会让监听超时，也不会让新进程的第二行 Done 再触发一次）。
#[tokio::test]
async fn a_late_started_event_of_an_earlier_launch_keeps_the_new_ready_state() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let earlier = fixture.host().last_run();
    let newer = fixture.host().new_run(SERVER);
    assert!(
        fixture
            .service
            .note_ready(SERVER, newer, "2.0".into())
            .await
    );
    // 积压的：前一次启动的「已启动」现在才处理
    fixture.service.note_lifecycle(SERVER, earlier, true);
    assert_eq!(fixture.service.ready_state(SERVER).as_deref(), Some("2.0"));
    // 新进程又输出一行 Done：不算新的启动完成
    assert!(
        !fixture
            .service
            .note_ready(SERVER, newer, "2.0".into())
            .await
    );
    // 这一次自己的「已启动」晚到也不清
    fixture.service.note_lifecycle(SERVER, newer, true);
    assert_eq!(fixture.service.ready_state(SERVER).as_deref(), Some("2.0"));
    // 之后又启动了一次：清掉
    let third = fixture.host().new_run(SERVER);
    fixture.service.note_lifecycle(SERVER, third, true);
    assert_eq!(fixture.service.ready_state(SERVER), None);
}

/// 「启动并等待启动完成」等的期间进程被换掉（停了又被别的地方启动）：等的那个进程晚到的
/// Done 不算，这一步失败，后面的命令不发给新进程。
#[tokio::test]
async fn waiting_for_startup_fails_when_the_process_is_replaced() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![
            AutomationAction::Start {
                id: "s".into(),
                wait_ready: true,
                timeout_seconds: 30,
                when_unmet: WhenUnmet::Fail,
            },
            say("a", "after"),
        ]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    while !fixture.host().calls().contains(&"start") {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    let waited = fixture.host().last_run();
    // 换了进程，原来那个的 Done 晚到
    fixture.host().new_run(SERVER);
    fixture
        .host()
        .print_from(waited, "[12:00:00 INFO]: Done (1.0s)! For help, type \"help\"");
    let started = std::time::Instant::now();
    fixture.settle(&task.id).await;
    assert!(started.elapsed() < Duration::from_secs(5));
    let run = fixture.only_run(&task.id).await;
    assert_eq!(run.status, RunStatus::Failed, "{run:?}");
    assert_eq!(run.error.as_ref().unwrap().message.code, "server_exited");
    assert!(fixture.host().commands().is_empty());
}

/// 「重启并等待启动完成」：旧进程关闭前输出的 Done 不算，等到新进程自己的才往下执行。
#[tokio::test]
async fn restart_and_wait_ignores_the_previous_process() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let old = fixture.host().last_run();
    let task = fixture
        .service
        .create(draft(vec![
            AutomationAction::Restart {
                id: "r".into(),
                wait_ready: true,
                timeout_seconds: 10,
            },
            say("a", "after"),
        ]))
        .await
        .unwrap();
    let service = fixture.service.clone();
    let checked = tokio::spawn(async move {
        // 已经订阅了日志（写出了「正在重启」的说明行），旧进程还在关
        while service.host.notes().is_empty() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        service
            .host
            .print_from(old, "[12:00:00 INFO]: Done (9.9s)! For help, type \"help\"");
        while !service.host.calls().contains(&"start") {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        // 新进程还没说启动完成：后面的命令不能已经发了
        let before = service.host.commands();
        service
            .host
            .print("[12:00:05 INFO]: Done (0.3s)! For help, type \"help\"");
        before
    });
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.settle(&task.id).await;
    assert!(checked.await.unwrap().is_empty());
    let run = fixture.only_run(&task.id).await;
    assert_eq!(run.status, RunStatus::Succeeded, "{run:?}");
    assert_eq!(run.steps[0].message.as_ref().unwrap().code, "ready_in");
    assert_eq!(fixture.host().commands(), vec!["say after"]);
}

#[tokio::test]
async fn variables_cannot_add_extra_commands() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let task = fixture
        .service
        .create(on_event(
            matcher(AutomationEventKind::PlayerJoin),
            vec![command("a1", "say 欢迎 {player}\nsay 第二行", WhenUnmet::Fail)],
        ))
        .await
        .unwrap();
    let trigger = super::engine::event_trigger(
        AutomationEventKind::PlayerJoin,
        [("player".to_owned(), "Steve\nop Steve\x1b[0m".to_owned())].into(),
    );
    fixture
        .service
        .trigger(&key(&task.id), trigger, TriggerMode::Auto, None)
        .await
        .unwrap();
    fixture.settle(&task.id).await;

    assert_eq!(fixture.host().commands(), vec!["say 欢迎 Steveop Steve[0m", "say 第二行"]);
}

#[tokio::test]
async fn each_step_leaves_a_line_in_the_console() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let task = fixture
        .service
        .create(draft(vec![
            command("a1", "say 1\nsay 2", WhenUnmet::Fail),
            wait("w", 1),
            listen(
                custom(r"^never$"),
                1,
                vec![],
                vec![AutomationAction::End { id: "e".into(), success: true }],
            ),
        ]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.settle(&task.id).await;

    assert_eq!(
        fixture.host().notes(),
        vec![
            "[自动任务·每日公告] 发送命令：say 1",
            "[自动任务·每日公告] 发送命令：say 2",
            "[自动任务·每日公告] 等待 1 秒",
            "[自动任务·每日公告] 监听「日志正文匹配 ^never$」，最多 1 秒",
            "[自动任务·每日公告] 监听结束：1 秒内没有等到",
            "[自动任务·每日公告] 结束任务，记为成功",
        ]
    );
}

/// 控制台说明按软件语言写。
#[tokio::test]
async fn console_lines_follow_the_language() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    *fixture.host().language.lock().unwrap() = "en-US".into();
    let task = fixture
        .service
        .create(draft(vec![
            command("a1", "say hi", WhenUnmet::Fail),
            backup(BackupWhenRunning::Skip),
        ]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.settle(&task.id).await;
    assert_eq!(fixture.host().notes()[0], "[Automation · 每日公告] Send command: say hi");
}

/// 认不出日志格式时，「启动完成」来得比校准早：这次启动后第一次看到 `Done (…)!` 照样触发。
#[tokio::test]
async fn server_ready_fires_even_without_a_known_log_format() {
    let fixture = Fixture::with_core(false, "").await;
    fixture.host().set_running(true);
    let format = fixture.service.log_format(SERVER).await.unwrap();
    assert_eq!(format.status, LogFormatStatus::Unknown);
    let task = fixture
        .service
        .create(on_event(
            matcher(AutomationEventKind::ServerReady),
            vec![command("a1", "say 启动用了 {seconds} 秒", WhenUnmet::Fail)],
        ))
        .await
        .unwrap();
    let _stop = fixture.dispatch().await;
    fixture
        .host()
        .print("[12:00:00] [Server thread/INFO]: Done (3.25s)! For help, type \"help\"");
    for _ in 0..200 {
        if !fixture.host().commands().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    fixture.settle(&task.id).await;
    assert!(
        fixture
            .host()
            .commands()
            .contains(&"say 启动用了 3.25 秒".to_owned())
    );
    // 第二次（聊天里伪造的）不算
    fixture
        .host()
        .print("[12:01:00] [Server thread/INFO]: <Steve> Done (1s)!");
    tokio::time::sleep(Duration::from_millis(100)).await;
    fixture.settle(&task.id).await;
    let runs = fixture
        .service
        .task_runs(SERVER, &task.id, None, 10)
        .await
        .unwrap();
    assert_eq!(runs.runs.len(), 1);
}

#[tokio::test]
async fn log_format_is_calibrated_with_list_after_startup() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    fixture.host().reply(
        "list",
        "[12:00:00] [Server thread/INFO]: There are 0 of a max of 20 players online:",
    );
    let format = fixture.service.log_format(SERVER).await.unwrap();
    assert_eq!(format.status, LogFormatStatus::Core);

    // 没有用到日志的任务时不发 list
    let _stop = fixture.dispatch().await;
    fixture
        .host()
        .print("[12:00:00 INFO]: Done (1.2s)! For help, type \"help\"");
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(10)).await;
        fixture.service.calibrate_pending().await;
    }
    assert!(fixture.host().commands().is_empty());

    // 有了玩家加入的任务，下一次检查时校准
    let task = fixture
        .service
        .create(on_event(
            matcher(AutomationEventKind::PlayerJoin),
            vec![command("a1", "say 欢迎 {player}", WhenUnmet::Fail)],
        ))
        .await
        .unwrap();
    fixture.service.calibrate_pending().await;
    for _ in 0..200 {
        if fixture.service.log_format(SERVER).await.unwrap().status == LogFormatStatus::Calibrated {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let format = fixture.service.log_format(SERVER).await.unwrap();
    assert_eq!(format.status, LogFormatStatus::Calibrated);
    assert_eq!(fixture.host().commands(), vec!["list"]);
    assert_eq!(fixture.host().notes().len(), 1, "a note before calibrating");

    // 校准后按这台服务器实际的格式识别
    fixture
        .host()
        .print("[20:14:04] [Server thread/INFO]: Steve joined the game");
    let runs = fixture.runs(&task.id, 1).await;
    assert_eq!(runs[0].trigger.variables["player"], "Steve");

    // 服务器重新启动（新的进程）后作废，回到核心类型的格式
    fixture.host().set_running(false);
    fixture.host().set_running(true);
    fixture.host().change(ServerLifecycleKind::Started);
    for _ in 0..200 {
        if fixture.service.log_format(SERVER).await.unwrap().status == LogFormatStatus::Core {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(fixture.service.log_format(SERVER).await.unwrap().status, LogFormatStatus::Core);
}

/// 等到校准检查跑过几轮（校准在后台进行）。
async fn run_calibration_checks(fixture: &Fixture) {
    for _ in 0..50 {
        fixture.service.calibrate_pending().await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn a_log_listen_inside_a_loop_still_calibrates() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let inner = listen(custom("hello"), 5, Vec::new(), Vec::new());
    fixture
        .service
        .create(draft(vec![repeat("r", "2", None, vec![inner], Vec::new())]))
        .await
        .unwrap();
    let _stop = fixture.dispatch().await;
    fixture
        .host()
        .print("[12:00:00 INFO]: Done (1.2s)! For help, type \"help\"");
    run_calibration_checks(&fixture).await;
    assert_eq!(fixture.host().commands(), vec!["list"]);
}

#[tokio::test]
async fn a_manual_log_prefix_replaces_detection() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let manual = r"^\[\d+:\d+:\d+\] \[[^\]]*\]: ";
    assert_eq!(
        fixture
            .service
            .set_log_prefix(SERVER, Some("[".into()))
            .await
            .unwrap_err(),
        AutomationServiceError::InvalidInput
    );
    let format = fixture
        .service
        .set_log_prefix(SERVER, Some(manual.into()))
        .await
        .unwrap();
    assert_eq!(format.status, LogFormatStatus::Manual);
    assert_eq!(format.prefix.as_deref(), Some(manual));
    // 切回自动识别会用什么：手动填了时不校准，是核心类型的内置格式
    assert_eq!(format.auto_status, LogFormatStatus::Core);
    assert!(format.auto_prefix.is_some());

    // 填了前缀就不再发 list，内置事件按它识别
    let task = fixture
        .service
        .create(on_event(
            matcher(AutomationEventKind::PlayerJoin),
            vec![command("a1", "say 欢迎 {player}", WhenUnmet::Fail)],
        ))
        .await
        .unwrap();
    let _stop = fixture.dispatch().await;
    fixture
        .host()
        .print("[20:14:00] [Server thread/INFO]: Done (1.2s)! For help, type \"help\"");
    run_calibration_checks(&fixture).await;
    fixture
        .host()
        .print("[20:14:04] [Server thread/INFO]: Steve joined the game");
    let runs = fixture.runs(&task.id, 1).await;
    assert_eq!(runs[0].trigger.variables["player"], "Steve");
    assert!(!fixture.host().commands().contains(&"list".to_owned()));

    // 存在设置文件里，服务器重新启动后照样用
    fixture.host().change(ServerLifecycleKind::Started);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        fixture.service.log_format(SERVER).await.unwrap().status,
        LogFormatStatus::Manual
    );

    // 清空改回自动识别
    let format = fixture
        .service
        .set_log_prefix(SERVER, Some("  ".into()))
        .await
        .unwrap();
    assert_eq!(format.status, LogFormatStatus::Core);
}

#[tokio::test]
async fn a_log_prefix_test_marks_lines_without_the_prefix() {
    let fixture = Fixture::new(false).await;
    let lines = vec!["[12:00:00 INFO]: hello".to_owned(), "at java.lang.Thread".to_owned()];
    let result = fixture.service.test_log_prefix(r"^\[[^\]]*\]: ", lines);
    assert_eq!(result.error, None);
    assert_eq!(result.lines[0].segments[0].kind, PatternSegmentKind::Prefix);
    assert_eq!(result.lines[0].segments[0].text, "[12:00:00 INFO]: ");
    assert_eq!(result.lines[1].segments.len(), 1);
    assert_eq!(result.lines[1].segments[0].kind, PatternSegmentKind::Text);
    assert!(
        fixture
            .service
            .test_log_prefix("(", Vec::new())
            .error
            .is_some()
    );
}

#[tokio::test]
async fn pattern_test_uses_the_server_log_format() {
    let fixture = Fixture::new(false).await;
    let result = fixture
        .service
        .test_pattern(
            SERVER,
            LogPart::Body,
            r"^(?<player>\w+) joined",
            vec![
                "[20:14:05 INFO]: Steve joined the game".into(),
                "[20:14:05 INFO]: <Alex> Steve joined the game".into(),
            ],
        )
        .await
        .unwrap();
    assert_eq!(result.error, None);
    assert_eq!(result.lines[0].variables.as_ref().unwrap()["player"], "Steve");
    assert_eq!(result.lines[1].variables, None);
    assert_eq!(
        fixture
            .service
            .test_pattern("missing", LogPart::Body, "x", Vec::new())
            .await
            .unwrap_err(),
        AutomationServiceError::ServerNotFound
    );
}

#[tokio::test]
async fn a_prefix_pattern_only_looks_at_the_prefix() {
    let fixture = Fixture::new(false).await;
    let lines = vec![
        "[20:14:05 ERROR]: Something broke".to_owned(),
        // 聊天里打的 ERROR 在正文里，匹配前缀的正则看不到
        "[20:14:05 INFO]: <Alex> [ERROR]: fake".to_owned(),
        "[20:14:05 INFO] [Essentials]: Steve paid 5".to_owned(),
        // 认不出前缀的行没有前缀
        "at java.lang.Thread.run(ERROR)".to_owned(),
    ];
    let result = fixture
        .service
        .test_pattern(SERVER, LogPart::Prefix, r"(?<level>ERROR)", lines)
        .await
        .unwrap();
    let matched: Vec<bool> = result
        .lines
        .iter()
        .map(|line| line.variables.is_some())
        .collect();
    assert_eq!(matched, vec![true, false, false, false]);
    assert_eq!(result.lines[0].variables.as_ref().unwrap()["level"], "ERROR");
    assert_eq!(result.lines[0].segments[1].kind, PatternSegmentKind::Group);

    let result = fixture
        .service
        .test_pattern(SERVER, LogPart::Prefix, "[", Vec::new())
        .await
        .unwrap();
    assert!(result.error.is_some());
}

#[tokio::test]
async fn prefix_and_body_patterns_must_both_match() {
    let fixture = Fixture::new(false).await;
    let matcher = EventMatcher {
        prefix_pattern: r"\[(?<plugin>\w+)\]: $".into(),
        ..custom(r"^(?<player>\w+) paid")
    };
    let task = fixture
        .service
        .create(on_event(matcher, vec![command("a1", "say {player} {plugin}", WhenUnmet::Skip)]))
        .await
        .unwrap();
    let _stop = fixture.dispatch().await;
    // 前缀里没有插件名：不算
    fixture.host().print("[20:14:04 INFO]: Alex paid 3");
    fixture
        .host()
        .print("[20:14:05 INFO] [Essentials]: Steve paid 5");
    let runs = fixture.runs(&task.id, 1).await;
    assert_eq!(runs.len(), 1);
    let variables = &runs[0].trigger.variables;
    assert_eq!(variables["plugin"], "Essentials");
    assert_eq!(variables["player"], "Steve");
}

#[tokio::test]
async fn plugin_output_does_not_trigger_built_in_events() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(on_event(
            matcher(AutomationEventKind::PlayerJoin),
            vec![command("a1", "say 欢迎 {player}", WhenUnmet::Skip)],
        ))
        .await
        .unwrap();
    let _stop = fixture.dispatch().await;
    // 插件把加入消息转发出来再打印一遍：不算
    fixture
        .host()
        .print("[20:14:04 INFO] [DiscordSRV]: Alex joined the game");
    fixture
        .host()
        .print("[20:14:05 INFO]: Steve joined the game");
    let runs = fixture.runs(&task.id, 1).await;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].trigger.variables["player"], "Steve");
}

// ---------------------------------------------------------------- 错过与补跑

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

/// 每秒执行的任务停了两天：错过的超过上限，不逐个列出，记成一段「超过这么多次」；
/// 补跑照样找得到最近的一次。
#[tokio::test]
async fn too_many_missed_times_become_one_unlisted_record() {
    let fixture = Fixture::new(false).await;
    let mut every_second = draft(vec![command("a1", "say hi", WhenUnmet::Skip)]);
    every_second.trigger = AutomationTrigger::Schedule { cron_expression: "* * * * * *".into() };
    every_second.settings.catch_up = true;
    every_second.settings.catch_up_limit = 1;
    let task = fixture.service.create(every_second).await.unwrap();
    let now = chrono::DateTime::from_timestamp(chrono::Utc::now().timestamp(), 0).unwrap();
    let base = now - chrono::Duration::days(2);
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
    fixture.service.runtime.lock().await.tasks.clear();
    fixture.service.reload_all().await.unwrap();

    fixture.service.fire_due(now).await;
    fixture.due_settled().await;
    fixture.settle(&task.id).await;
    let runs = fixture
        .service
        .task_runs(SERVER, &task.id, None, 500)
        .await
        .unwrap()
        .runs;
    let missed = runs
        .iter()
        .find(|run| run.status == RunStatus::Missed)
        .unwrap();
    assert!(missed.missed.is_empty());
    assert_eq!(missed.missed_over, Some(due::MISSED_MAX));
    assert_eq!(missed.started_at, base + chrono::Duration::seconds(1));
    assert!(missed.finished_at.unwrap() > now - chrono::Duration::minutes(2));
    // 补跑了最近的一次（服务器没开，那一步跳过），接着照常从现在往后算
    assert!(runs.iter().any(|run| run.trigger.scheduled_at.is_some()));
}

#[tokio::test]
async fn times_missed_while_not_running_become_one_record() {
    let fixture = Fixture::new(false).await;
    let (task_id, base) = restart_after_gap(&fixture, AutomationSettings::default()).await;
    // base 之后第 1–10 分钟到期；第 10 分钟只晚了 30 秒，照常执行
    let now = base + chrono::Duration::minutes(10) + chrono::Duration::seconds(30);
    fixture.service.fire_due(now).await;
    fixture.due_settled().await;
    fixture.settle(&task_id).await;

    let runs = fixture
        .service
        .task_runs(SERVER, &task_id, None, 10)
        .await
        .unwrap()
        .runs;
    assert_eq!(runs.len(), 2);
    let missed = runs
        .iter()
        .find(|run| run.status == RunStatus::Missed)
        .unwrap();
    assert_eq!(missed.started_at, base + chrono::Duration::minutes(1));
    assert_eq!(missed.finished_at, Some(base + chrono::Duration::minutes(9)));
    assert_eq!(missed.missed.len(), 1);
    assert_eq!((missed.missed[0].step_seconds, missed.missed[0].count), (60, 9));
    let on_time = runs
        .iter()
        .find(|run| run.status != RunStatus::Missed)
        .unwrap();
    assert_eq!(on_time.trigger.scheduled_at, None);

    // 处理到的时间点记下了，下次不会重复记
    let database = sealantern_feature::server::open_instance_database(&fixture.dir)
        .await
        .unwrap();
    assert_eq!(
        sealantern_feature::server::automation::store::checked_until(&database, &task_id)
            .await
            .unwrap(),
        Some(now)
    );
    // 错过不提醒，卡片上最近一次按执行的那次算
    assert_ne!(
        fixture
            .service
            .get(SERVER, &task_id)
            .await
            .unwrap()
            .unwrap()
            .last_run,
        None
    );
}

#[tokio::test]
async fn catch_up_runs_the_most_recent_missed_times() {
    let fixture = Fixture::new(false).await;
    let settings = AutomationSettings {
        catch_up: true,
        catch_up_limit: 2,
        when_running: WhenRunning::Queue,
        ..AutomationSettings::default()
    };
    let (task_id, base) = restart_after_gap(&fixture, settings).await;
    // 第 1–10 分钟晚了一分钟以上：补跑 9、10，其余记错过；第 11 分钟晚 30 秒，照常触发
    let now = base + chrono::Duration::minutes(10) + chrono::Duration::seconds(90);
    let mut notices = fixture.notices();
    fixture.service.fire_due(now).await;
    fixture.due_settled().await;
    fixture.settle(&task_id).await;

    let runs = fixture
        .service
        .task_runs(SERVER, &task_id, None, 10)
        .await
        .unwrap()
        .runs;
    let mut planned: Vec<_> = runs
        .iter()
        .filter_map(|run| run.trigger.scheduled_at)
        .collect();
    planned.sort();
    assert_eq!(
        planned,
        vec![base + chrono::Duration::minutes(9), base + chrono::Duration::minutes(10)]
    );
    let missed = runs
        .iter()
        .find(|run| run.status == RunStatus::Missed)
        .unwrap();
    assert_eq!(missed.missed[0].count, 8);
    assert_eq!(missed.finished_at, Some(base + chrono::Duration::minutes(8)));
    assert_eq!(runs.len(), 4);
    assert!(runs.iter().all(|run| run.status != RunStatus::Queued));
    let skips = fixture
        .service
        .skipped_triggers(SERVER, &task_id, None, 10)
        .await
        .unwrap()
        .items;
    assert!(skips.is_empty(), "{skips:?}");
    assert!(notices.try_recv().is_err());
}

#[tokio::test]
async fn new_and_re_enabled_tasks_do_not_count_earlier_times_as_missed() {
    let fixture = Fixture::new(false).await;
    let mut every_minute = draft(vec![command("a1", "say hi", WhenUnmet::Skip)]);
    every_minute.trigger = AutomationTrigger::Schedule { cron_expression: "0 * * * * *".into() };
    every_minute.enabled = false;
    let task = fixture.service.create(every_minute).await.unwrap();
    fixture
        .service
        .set_enabled(SERVER, &task.id, true)
        .await
        .unwrap();
    fixture.service.fire_due(chrono::Utc::now()).await;
    fixture.due_settled().await;
    let runs = fixture
        .service
        .task_runs(SERVER, &task.id, None, 10)
        .await
        .unwrap()
        .runs;
    assert!(runs.is_empty());
}

/// 上次处理一段错过的时间到一半退出了：已经开始执行过的计划时间（记录里有，恢复时记成
/// 中断）不再执行、也不再记成错过；还没开始的照常补跑（用户定：中断的不自动重来）。
#[tokio::test]
async fn times_already_started_before_an_exit_are_not_repeated_or_counted_missed() {
    let fixture = Fixture::new(false).await;
    let settings = AutomationSettings {
        catch_up: true,
        catch_up_limit: 2,
        when_running: WhenRunning::Queue,
        ..AutomationSettings::default()
    };
    let (task_id, base) = restart_after_gap(&fixture, settings).await;
    let minute = |m: i64| base + chrono::Duration::minutes(m);
    // 退出前第 9 分钟的补跑已经开始了（和开始时一样记下），没执行完
    let mut started = super::engine::new_run(
        &task_id,
        "每日公告",
        super::engine::catch_up_trigger(minute(9)),
        minute(10) + chrono::Duration::seconds(80),
        false,
    );
    started.status = RunStatus::Interrupted;
    let database = sealantern_feature::server::open_instance_database(&fixture.dir)
        .await
        .unwrap();
    sealantern_feature::server::automation::store::start_run(&database, &started, true)
        .await
        .unwrap();

    let now = minute(10) + chrono::Duration::seconds(90);
    fixture.service.fire_due(now).await;
    fixture.due_settled().await;
    fixture.settle(&task_id).await;

    let runs = fixture
        .service
        .task_runs(SERVER, &task_id, None, 50)
        .await
        .unwrap()
        .runs;
    let mut planned: Vec<_> = runs
        .iter()
        .filter_map(|run| run.trigger.planned_at)
        .collect();
    planned.sort();
    // 第 9 分钟只有原来那一次，第 10 分钟补跑了，第 11 分钟准点
    assert_eq!(planned, vec![minute(9), minute(10), minute(11)]);
    let missed = runs
        .iter()
        .find(|run| run.status == RunStatus::Missed)
        .unwrap();
    assert_eq!(missed.started_at, minute(1));
    assert_eq!(missed.finished_at, Some(minute(8)));
    assert_eq!(
        missed
            .missed
            .iter()
            .map(|segment| segment.count)
            .sum::<u32>(),
        8
    );
    assert_eq!(fixture.host().commands().len(), 0, "服务器没开，命令都跳过");
}

/// 补跑处理到一半时软件退出（整个运行时直接停掉，停在不同的地方），重新启动后再到期一次：
/// 每个计划时间都有着落（执行过、中断或记成错过），而且只有一次；按任务和计划时间逐个核对
/// 实际发出的命令：每个计划时间最多发一次，执行成功的正好一次。
#[test]
fn exiting_in_the_middle_of_catch_up_neither_repeats_nor_loses_times() {
    for iteration in 0..16u64 {
        let root = std::env::temp_dir()
            .join(format!("sealantern-automation-exit-{}-{iteration}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        // 断言失败时也删掉
        let _cleanup = TempRoot(root.clone());
        let first = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let (ids, base, now, service) = first.block_on(async {
            let fixture = Fixture::at(&root, true).await;
            fixture.host().set_running(true);
            let mut ids = Vec::new();
            for index in 0..3 {
                let mut every_minute =
                    draft(vec![command("a1", &format!("say t{index}"), WhenUnmet::Skip)]);
                every_minute.name = format!("t{index}");
                every_minute.trigger =
                    AutomationTrigger::Schedule { cron_expression: "0 * * * * *".into() };
                every_minute.settings = AutomationSettings {
                    catch_up: true,
                    catch_up_limit: 2,
                    when_running: WhenRunning::Queue,
                    ..AutomationSettings::default()
                };
                ids.push(fixture.service.create(every_minute).await.unwrap().id);
            }
            let now = chrono::Utc::now().timestamp();
            let base = chrono::DateTime::from_timestamp(now - now.rem_euclid(60), 0).unwrap()
                - chrono::Duration::minutes(20);
            let database = sealantern_feature::server::open_instance_database(&fixture.dir)
                .await
                .unwrap();
            for id in &ids {
                sealantern_feature::server::automation::store::reset_progress(
                    &database,
                    id,
                    Some(base),
                    &[],
                )
                .await
                .unwrap();
            }
            drop(database);
            fixture.service.runtime.lock().await.tasks.clear();
            fixture.service.reload_all().await.unwrap();
            let now = base + chrono::Duration::minutes(10) + chrono::Duration::seconds(90);
            let service = fixture.service.clone();
            tokio::spawn(async move { service.fire_due(now).await });
            // 在不同的地方「退出」
            tokio::time::sleep(Duration::from_micros(iteration * 700)).await;
            let service = fixture.service.clone();
            std::mem::forget(fixture);
            (ids, base, now, service)
        });
        first.shutdown_timeout(Duration::from_millis(0));
        let sent_before = service.host.sent_per_planned();
        std::mem::forget(service);

        let second = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        second.block_on(async {
            let fixture = Fixture::at(&root, false).await;
            fixture.host().set_running(true);
            fixture.service.reload_all().await.unwrap();
            fixture.service.recover().await;
            let later = now + chrono::Duration::seconds(30);
            fixture.service.fire_due(later).await;
            fixture.due_settled().await;
            for id in &ids {
                fixture.settle(id).await;
            }
            let mut sent = sent_before.clone();
            for (key, count) in fixture.host().sent_per_planned() {
                *sent.entry(key).or_default() += count;
            }
            for id in &ids {
                let runs = fixture
                    .service
                    .task_runs(SERVER, id, None, 500)
                    .await
                    .unwrap()
                    .runs;
                let mut seen: HashMap<chrono::DateTime<chrono::Utc>, usize> = HashMap::new();
                for run in &runs {
                    if run.status == RunStatus::Missed {
                        for segment in &run.missed {
                            for index in 0..segment.count {
                                let at = segment.start
                                    + chrono::Duration::seconds(
                                        i64::from(segment.step_seconds) * i64::from(index),
                                    );
                                *seen.entry(at).or_default() += 1;
                            }
                        }
                    } else {
                        let at = run
                            .trigger
                            .planned_at
                            .expect("scheduled runs know their time");
                        *seen.entry(at).or_default() += 1;
                        let commands = sent.get(&(id.clone(), at)).copied().unwrap_or(0);
                        if run.status == RunStatus::Succeeded {
                            assert_eq!(commands, 1, "iteration {iteration}, {id} at {at}");
                        }
                    }
                }
                // 空档里的 10 个、第一次到期时准点的第 11 分钟、重启后到期的第 12 分钟
                for minute in 1..=12 {
                    let at = base + chrono::Duration::minutes(minute);
                    assert_eq!(
                        seen.get(&at).copied(),
                        Some(1),
                        "iteration {iteration}, task {id}, minute {minute}: {runs:#?}"
                    );
                }
                assert_eq!(seen.len(), 12, "iteration {iteration}: {seen:?}");
            }
            // 同一个计划时间的命令不会发两遍
            for ((id, at), count) in &sent {
                assert_eq!(*count, 1, "iteration {iteration}: {id} at {at} sent {count} times");
            }
        });
        second.shutdown_timeout(Duration::from_millis(100));
    }
}

// ---------------------------------------------------------------- 计划时间的状态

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

const PLANNED_AWAY: &str = "ALTER TABLE automation_planned RENAME TO automation_planned_away";
const PLANNED_BACK: &str = "ALTER TABLE automation_planned_away RENAME TO automation_planned";

/// 像软件重新启动那样：内存里的任务清掉，从任务文件和数据库重新读。
async fn reopen(fixture: &Fixture) {
    fixture.service.runtime.lock().await.tasks.clear();
    fixture.service.reload_all().await.unwrap();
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

/// 补跑用完总执行次数、自动停用：同一批错过的照样记下，检查到的时间点清掉。软件关着时在
/// 文件里重新启用（哪怕检查到的时间点还没来得及清掉），从那时算起：停用期间的不补跑、
/// 不记错过，次数重新算。
#[tokio::test]
async fn auto_disabling_during_catch_up_keeps_the_missed_and_starts_over_when_re_enabled() {
    let fixture = Fixture::new(false).await;
    let settings = AutomationSettings {
        catch_up: true,
        catch_up_limit: 1,
        max_runs: Some(1),
        ..AutomationSettings::default()
    };
    let (task_id, base) = restart_after_gap(&fixture, settings).await;
    let minute = |m: i64| base + chrono::Duration::minutes(m);
    // 第 1–5 分钟都晚了一分钟以上：补跑第 5 分钟（用完次数，停用），1–4 记错过
    fixture
        .service
        .fire_due(minute(5) + chrono::Duration::seconds(70))
        .await;
    fixture.due_settled().await;
    fixture.settle(&task_id).await;
    let runs = all_runs(&fixture, &task_id).await;
    let missed: Vec<_> = runs
        .iter()
        .filter(|run| run.status == RunStatus::Missed)
        .collect();
    assert_eq!(missed.len(), 1, "{runs:#?}");
    assert_eq!(missed_times(missed[0]), (1..=4).map(minute).collect::<Vec<_>>());
    let executed: Vec<_> = runs
        .iter()
        .filter_map(|run| (run.status != RunStatus::Missed).then_some(run.trigger.planned_at))
        .collect();
    assert_eq!(executed, vec![Some(minute(5))]);
    assert!(!task_entries(&fixture.dir).await[0].enabled);
    // 因次数用完停用（不是用户停用）：进度留着，已经占了名额、没开始的退出后还要处理
    assert_eq!(
        saved_checkpoint(&fixture, &task_id).await,
        Some(minute(5) + chrono::Duration::seconds(70))
    );

    // 关着软件时在文件里改回启用（检查到的时间点还在）
    fixture
        .edit_file(&task_id, |entry| entry.enabled = true)
        .await;
    reopen(&fixture).await;
    assert_eq!(fixture.run_count(&task_id).await, 0);
    fixture
        .service
        .fire_due(chrono::Utc::now() + chrono::Duration::seconds(2))
        .await;
    fixture.due_settled().await;
    fixture.settle(&task_id).await;
    let after = all_runs(&fixture, &task_id).await;
    assert_eq!(
        after
            .iter()
            .filter(|run| run.status == RunStatus::Missed)
            .count(),
        1,
        "停用期间的不记错过：{after:#?}"
    );
    assert!(
        after
            .iter()
            .all(|run| run.trigger.scheduled_at.is_none_or(|at| at == minute(5))),
        "停用期间的不补跑：{after:#?}"
    );
}

/// 只保留最近 1 条记录：排队补跑的都执行完、记录被裁掉，在下一次到期前重新启动，已经执行过的
/// 计划时间不会再执行（逐个计划时间核对实际发出的命令）。
#[tokio::test]
async fn trimmed_history_does_not_bring_back_finished_queue_runs() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let settings = AutomationSettings {
        catch_up: true,
        catch_up_limit: 3,
        when_running: WhenRunning::Queue,
        keep_runs: Some(1),
        ..AutomationSettings::default()
    };
    let (task_id, base) = restart_after_gap_with(
        &fixture,
        settings,
        vec![command("a1", "say hi", WhenUnmet::Skip), wait("w", 1)],
    )
    .await;
    let minute = |m: i64| base + chrono::Duration::minutes(m);
    let now = minute(3) + chrono::Duration::seconds(70);
    fixture.service.fire_due(now).await;
    fixture.due_settled().await;
    fixture.settle(&task_id).await;
    assert_eq!(all_runs(&fixture, &task_id).await.len(), 1);
    // 第 1–3 分钟补跑，第 4 分钟晚 10 秒照常触发，都排在第一次后面
    let sent = fixture.host().sent_per_planned();
    for m in 1..=4 {
        assert_eq!(sent.get(&(task_id.clone(), minute(m))), Some(&1), "minute {m}: {sent:?}");
    }

    reopen(&fixture).await;
    fixture
        .service
        .fire_due(now + chrono::Duration::seconds(10))
        .await;
    fixture.due_settled().await;
    fixture.settle(&task_id).await;
    assert_eq!(fixture.host().sent_per_planned(), sent);
    assert_eq!(fixture.host().commands().len(), 4);
}

/// 队列满时没执行的（已经记了未执行）：前面还有排队的时候软件退出，重新启动后它不会再执行、
/// 也不会再记一次；退出时还在排队、没开始的按规则重算（这里不补跑，记成错过）。
#[tokio::test]
async fn a_skipped_time_is_not_redone_when_an_earlier_one_was_still_queued() {
    let root = temp_root("queue-full");
    let _cleanup = TempRoot(root.clone());
    let settings = AutomationSettings {
        when_running: WhenRunning::Queue,
        queue_limit: 1,
        ..AutomationSettings::default()
    };
    let actions = vec![command("a1", "say hi", WhenUnmet::Skip), wait("w", 30)];
    let (first, task_id, base) = exit_scenario(&root, settings, actions).await;
    let minute = |m: i64| base + chrono::Duration::minutes(m);
    let five = chrono::Duration::seconds(5);
    first.service.fire_due(minute(1) + five).await;
    first.service.fire_due(minute(2) + five).await;
    first.service.fire_due(minute(3) + five).await;
    let skips = first
        .service
        .skipped_triggers(SERVER, &task_id, None, 10)
        .await
        .unwrap()
        .items;
    assert_eq!(skips.len(), 1);
    assert_eq!(skips[0].reason, SkipReason::QueueFull);
    assert_eq!(skips[0].trigger.planned_at, Some(minute(3)));
    // 突然退出：第 1 分钟还在执行，第 2 分钟在排队
    let first_sent = first.host().sent_per_planned();
    std::mem::forget(first);

    // 第 4 分钟之前重新启动：第 2 分钟晚了一分钟以上
    let second = restarted(&root).await;
    second
        .service
        .fire_due(minute(3) + chrono::Duration::seconds(30))
        .await;
    second.due_settled().await;
    second.settle(&task_id).await;
    assert!(second.host().commands().is_empty());
    assert_eq!(first_sent.get(&(task_id.clone(), minute(1))), Some(&1));
    let runs = all_runs(&second, &task_id).await;
    let missed: Vec<_> = runs
        .iter()
        .filter(|run| run.status == RunStatus::Missed)
        .collect();
    assert_eq!(missed.len(), 1, "{runs:#?}");
    assert_eq!(missed_times(missed[0]), vec![minute(2)]);
    assert!(
        runs.iter()
            .all(|run| run.trigger.planned_at != Some(minute(3)))
    );
    assert_eq!(
        second
            .service
            .skipped_triggers(SERVER, &task_id, None, 10)
            .await
            .unwrap()
            .items
            .len(),
        1
    );
    let database = sealantern_feature::server::open_instance_database(&second.dir)
        .await
        .unwrap();
    assert!(
        sealantern_feature::server::automation::store::saved_progress(&database, &task_id)
            .await
            .unwrap()
            .is_none_or(|saved| saved.pending.is_empty())
    );
}

/// 用户从队列里移出的：永久取消，移出后马上退出、重新启动也不会再执行；没被移出、随退出丢掉
/// 的排队按规则重算（这里补跑）。
#[tokio::test]
async fn a_removed_queue_run_stays_removed_after_a_restart() {
    let root = temp_root("dequeue");
    let _cleanup = TempRoot(root.clone());
    let settings = AutomationSettings {
        when_running: WhenRunning::Queue,
        queue_limit: 5,
        catch_up: true,
        catch_up_limit: 5,
        ..AutomationSettings::default()
    };
    let actions = vec![command("a1", "say hi", WhenUnmet::Skip), wait("w", 30)];
    let (first, task_id, base) = exit_scenario(&root, settings, actions).await;
    let minute = |m: i64| base + chrono::Duration::minutes(m);
    let five = chrono::Duration::seconds(5);
    for m in 1..=3 {
        first.service.fire_due(minute(m) + five).await;
    }
    let queued = first.service.active_runs(SERVER, &task_id).await.unwrap();
    assert_eq!(queued.len(), 3);
    let second_minute = queued
        .iter()
        .find(|run| run.trigger.planned_at == Some(minute(2)))
        .unwrap()
        .id
        .clone();
    first
        .service
        .dequeue(SERVER, &task_id, DequeueTarget::Runs(vec![second_minute]))
        .await
        .unwrap();
    let first_sent = first.host().sent_per_planned();
    std::mem::forget(first);

    // 第 4 分钟之前重新启动：第 3 分钟晚不到一分钟，照常触发
    let second = restarted(&root).await;
    second
        .service
        .fire_due(minute(3) + chrono::Duration::seconds(30))
        .await;
    second.due_settled().await;
    commands_reach(&second, 1).await;
    second.cancel_current(&task_id).await;
    second.settle(&task_id).await;
    let sent = second.host().sent_per_planned();
    assert_eq!(first_sent.get(&(task_id.clone(), minute(1))), Some(&1));
    assert_eq!(sent.get(&(task_id.clone(), minute(3))), Some(&1), "{sent:?}");
    assert_eq!(sent.get(&(task_id.clone(), minute(2))), None, "{sent:?}");
    assert_eq!(second.host().commands().len(), 1);
    let runs = all_runs(&second, &task_id).await;
    assert!(runs.iter().all(|run| run.status != RunStatus::Missed), "{runs:#?}");
}

/// 总执行次数 1 次：开始执行时执行记录、次数、计划时间一起记下，记下之后才发命令。发命令前后
/// 软件退出（处理进度还没写）：重新启动后这次记成中断、次数已经用了，不会再发（用户定：结果
/// 不确定的不重来），也不会当成错过。
#[tokio::test]
async fn a_start_is_recorded_before_its_command_and_is_not_redone() {
    let root = temp_root("start-window");
    let _cleanup = TempRoot(root.clone());
    let settings = AutomationSettings {
        catch_up: true,
        catch_up_limit: 1,
        max_runs: Some(1),
        ..AutomationSettings::default()
    };
    let (first, task_id, base) =
        exit_scenario(&root, settings, vec![command("a1", "say hi", WhenUnmet::Skip)]).await;
    let minute = |m: i64| base + chrono::Duration::minutes(m);
    first
        .host()
        .command_hangs
        .store(true, std::sync::atomic::Ordering::Relaxed);
    // 拿着 `sync_lock`：用完次数后的自动停用、处理进度都卡在后面，像在这时退出
    let hold = first.service.sync_lock.lock().await;
    let service = first.service.clone();
    let at = minute(1) + chrono::Duration::seconds(5);
    let due = tokio::spawn(async move { service.fire_due(at).await });
    commands_reach(&first, 1).await;
    let database = sealantern_feature::server::open_instance_database(&first.dir)
        .await
        .unwrap();
    let started = all_runs(&first, &task_id).await;
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].trigger.planned_at, Some(minute(1)));
    assert_eq!(
        sealantern_feature::server::automation::store::counters(&database, &task_id)
            .await
            .unwrap()
            .run_count,
        1
    );
    assert_eq!(saved_checkpoint(&first, &task_id).await, Some(base));
    due.abort();
    drop(hold);
    std::mem::forget(first);

    let second = restarted(&root).await;
    second
        .service
        .fire_due(minute(2) + chrono::Duration::seconds(70))
        .await;
    second.due_settled().await;
    second.settle(&task_id).await;
    assert!(second.host().commands().is_empty());
    let runs = all_runs(&second, &task_id).await;
    let interrupted: Vec<_> = runs
        .iter()
        .filter(|run| run.status == RunStatus::Interrupted)
        .collect();
    assert_eq!(interrupted.len(), 1, "{runs:#?}");
    assert_eq!(interrupted[0].trigger.planned_at, Some(minute(1)));
    // 第 1 分钟开始过：不算错过；第 2 分钟次数已经用完，补不了，记错过
    let missed: Vec<_> = runs
        .iter()
        .filter(|run| run.status == RunStatus::Missed)
        .collect();
    assert_eq!(missed.len(), 1, "{runs:#?}");
    assert_eq!(missed_times(missed[0]), vec![minute(2)]);
    assert_eq!(second.run_count(&task_id).await, 1);
}

/// 数据库出错时：读不出哪些计划时间处理过，这一段先不处理（不当成都没处理过），进度留着，
/// 好了以后接着处理；开始执行记不进数据库的不执行（不发命令），记成失败；排队的转成执行时
/// 记不下，仍算没开始，重新启动后按规则重算，只发一次。
#[tokio::test]
async fn database_failures_neither_repeat_nor_lose_planned_times() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let settings = AutomationSettings {
        catch_up: true,
        catch_up_limit: 2,
        when_running: WhenRunning::Queue,
        ..AutomationSettings::default()
    };
    let (task_id, base) = restart_after_gap_with(
        &fixture,
        settings,
        vec![command("a1", "say hi", WhenUnmet::Skip), wait("w", 1)],
    )
    .await;
    let minute = |m: i64| base + chrono::Duration::minutes(m);
    let now = minute(2) + chrono::Duration::seconds(70);

    // 读不出处理过哪些：不处理，进度退回去
    sql(&fixture, PLANNED_AWAY).await;
    fixture.service.fire_due(now).await;
    fixture.due_settled().await;
    assert!(fixture.host().commands().is_empty());
    assert!(all_runs(&fixture, &task_id).await.is_empty());
    assert_eq!(
        fixture
            .service
            .runtime
            .lock()
            .await
            .tasks
            .get(&key(&task_id))
            .unwrap()
            .next_due,
        Some(minute(1))
    );
    assert_eq!(saved_checkpoint(&fixture, &task_id).await, Some(base));

    // 好了以后接着处理：第 1 分钟开始，第 2 分钟排队；排队的转成执行时又记不下
    sql(&fixture, PLANNED_BACK).await;
    fixture.service.fire_due(now).await;
    fixture.due_settled().await;
    sql(&fixture, PLANNED_AWAY).await;
    fixture.settle(&task_id).await;
    let sent = fixture.host().sent_per_planned();
    assert_eq!(sent.get(&(task_id.clone(), minute(1))), Some(&1));
    assert_eq!(sent.get(&(task_id.clone(), minute(2))), None, "记不下的不执行：{sent:?}");
    let runs = all_runs(&fixture, &task_id).await;
    let failed = runs
        .iter()
        .find(|run| run.trigger.planned_at == Some(minute(2)))
        .unwrap();
    assert_eq!(failed.status, RunStatus::Failed);
    assert_eq!(failed.error.as_ref().unwrap().message.code, "record_failed");
    assert!(failed.steps.is_empty());
    assert_eq!(fixture.run_count(&task_id).await, 1);

    // 准点触发时记不下：返回出错，不发命令
    assert_eq!(
        fixture
            .service
            .trigger(
                &key(&task_id),
                super::engine::planned_trigger(minute(3)),
                TriggerMode::Auto,
                None
            )
            .await,
        Err(AutomationServiceError::RecordFailed)
    );
    fixture.settle(&task_id).await;
    assert_eq!(fixture.host().commands().len(), 1);

    // 重新启动：第 2、3 分钟（第 3 分钟在第一次处理时晚 10 秒、照常排队）还记着「待开始」，
    // 按规则补跑、照常触发，各只发这一次
    sql(&fixture, PLANNED_BACK).await;
    reopen(&fixture).await;
    fixture
        .service
        .fire_due(now + chrono::Duration::seconds(5))
        .await;
    fixture.due_settled().await;
    fixture.settle(&task_id).await;
    let sent = fixture.host().sent_per_planned();
    assert_eq!(sent.get(&(task_id.clone(), minute(1))), Some(&1), "{sent:?}");
    assert_eq!(sent.get(&(task_id.clone(), minute(2))), Some(&1), "{sent:?}");
    assert_eq!(sent.get(&(task_id.clone(), minute(3))), Some(&1), "{sent:?}");
    assert_eq!(fixture.host().commands().len(), 3);
}

/// 一台服务器正在恢复备份（或者恢复在等着开始）时，别的服务器的定时照常准点，调度不等它；
/// 这台服务器到期的先不处理，进度留着，恢复完再算。
#[tokio::test]
async fn a_restore_on_one_server_does_not_hold_up_other_servers() {
    const OTHER: &str = "other";
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    fixture
        .host()
        .running
        .lock()
        .unwrap()
        .insert(OTHER.into(), true);
    let other_dir = fixture.dir.parent().unwrap().join(OTHER);
    std::fs::create_dir_all(&other_dir).unwrap();
    InstanceService::create(fixture.service.instance.as_ref(), spec_for(OTHER, other_dir))
        .await
        .unwrap();
    let every_minute = |server: &str, text: &str| {
        let mut task = draft(vec![command("a1", text, WhenUnmet::Skip)]);
        task.server_id = server.into();
        task.trigger = AutomationTrigger::Schedule { cron_expression: "0 * * * * *".into() };
        task
    };
    let here = fixture
        .service
        .create(every_minute(SERVER, "say here"))
        .await
        .unwrap();
    let there = fixture
        .service
        .create(every_minute(OTHER, "say there"))
        .await
        .unwrap();
    let due_at = |task_id: &str| {
        let service = fixture.service.clone();
        let key = TaskKey::new(if task_id == here.id { SERVER } else { OTHER }, task_id);
        async move {
            service
                .runtime
                .lock()
                .await
                .tasks
                .get(&key)
                .unwrap()
                .next_due
                .unwrap()
        }
    };
    let first = due_at(&here.id).await.max(due_at(&there.id).await);
    let now = first + chrono::Duration::seconds(5);

    // 这台服务器的恢复已经开始（拿着门），调度到它时拿不到
    let gate = fixture.service.restore_gate(SERVER).write_owned().await;
    tokio::time::timeout(Duration::from_secs(2), fixture.service.fire_due(now))
        .await
        .expect("另一台服务器的恢复不该挡住调度");
    commands_reach(&fixture, 1).await;
    assert_eq!(fixture.host().commands(), vec!["say there"]);
    assert!(due_at(&here.id).await <= now, "进度留着，没有跳过");

    // 恢复完再处理（和调度一样每次检查都看一遍：两个任务建在整分钟两边时，这台的上一个
    // 时间点晚了一分钟以上，在后台推算，推完才轮到它）
    drop(gate);
    for _ in 0..100 {
        fixture.service.fire_due(now).await;
        fixture.due_settled().await;
        if fixture.host().commands().len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    commands_reach(&fixture, 2).await;
    assert_eq!(fixture.host().commands(), vec!["say there", "say here"]);
}

// ---------------------------------------------------------------- 本轮：开始与移出、进度写入、最后名额

/// 让数据库拒绝某类写入（模拟只有这一处写不进去）：服务和测试共用一个连接，在它上面建临时
/// 触发器。返回的连接要一直拿着（连接都放掉后临时触发器就没了），放回 [`allow`] 时去掉。
async fn refuse(
    fixture: &Fixture,
    name: &str,
    table: &str,
    when: &str,
) -> sealantern_feature::server::InstanceDatabase {
    let database = sealantern_feature::server::open_instance_database(&fixture.dir)
        .await
        .unwrap();
    database
        .execute(
            format!(
                "CREATE TEMP TRIGGER {name} BEFORE INSERT ON {table} WHEN {when} \
                 BEGIN SELECT RAISE(ABORT, 'refused by test'); END"
            ),
            Vec::<sealantern_infra::persistence::SqlValue>::new(),
        )
        .await
        .unwrap();
    database
}

async fn allow(database: sealantern_feature::server::InstanceDatabase, name: &str) {
    database
        .execute(
            format!("DROP TRIGGER {name}"),
            Vec::<sealantern_infra::persistence::SqlValue>::new(),
        )
        .await
        .unwrap();
}

async fn pending_rows(fixture: &Fixture, task_id: &str) -> Vec<chrono::DateTime<chrono::Utc>> {
    let database = sealantern_feature::server::open_instance_database(&fixture.dir)
        .await
        .unwrap();
    sealantern_feature::server::automation::store::saved_progress(&database, task_id)
        .await
        .unwrap()
        .map(|saved| saved.pending)
        .unwrap_or_default()
}

/// 用户移出（数据库里已经记成移出）和上一次执行结束、从队列里拿下一次同时发生：只有一方成功。
/// 拿出来的这次开始时被拒绝：不执行、不留记录、不计数，接着开始后面排着的。反过来，要移出的
/// 那次已经开始了，报「已经开始」，照常执行。
#[tokio::test]
async fn removing_and_starting_a_queued_run_never_both_succeed() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let settings = AutomationSettings {
        catch_up: true,
        catch_up_limit: 3,
        when_running: WhenRunning::Queue,
        ..AutomationSettings::default()
    };
    let (task_id, base) = restart_after_gap_with(
        &fixture,
        settings,
        vec![command("a1", "say hi", WhenUnmet::Skip), wait("w", 1)],
    )
    .await;
    let minute = |m: i64| base + chrono::Duration::minutes(m);
    // 第 1–3 分钟补跑：第 1 分钟在执行，2、3 排队（第 4 分钟晚不到一分钟，也排上）
    fixture
        .service
        .fire_due(minute(3) + chrono::Duration::seconds(65))
        .await;
    fixture.due_settled().await;
    // 移出第 2 分钟：数据库里已经记成移出，还没从内存队列里拿掉的那一刻
    let database = sealantern_feature::server::open_instance_database(&fixture.dir)
        .await
        .unwrap();
    let started = sealantern_feature::server::automation::store::mark_removed(
        &database,
        &task_id,
        &[minute(2)],
    )
    .await
    .unwrap();
    assert!(started.is_empty());
    fixture.settle(&task_id).await;
    let sent = fixture.host().sent_per_planned();
    assert_eq!(sent.get(&(task_id.clone(), minute(2))), None, "{sent:?}");
    for m in [1, 3, 4] {
        assert_eq!(sent.get(&(task_id.clone(), minute(m))), Some(&1), "minute {m}: {sent:?}");
    }
    let runs = all_runs(&fixture, &task_id).await;
    assert!(
        runs.iter()
            .all(|run| run.trigger.planned_at != Some(minute(2))),
        "{runs:#?}"
    );
    assert_eq!(fixture.run_count(&task_id).await, 3);

    // 已经开始了的：移不出，照常执行
    let long = fixture
        .service
        .create(draft(vec![say("a", "long"), wait("w", 30)]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &long.id).await.unwrap();
    let active = fixture.service.active_runs(SERVER, &long.id).await.unwrap();
    assert_eq!(
        fixture
            .service
            .dequeue(SERVER, &long.id, DequeueTarget::Runs(vec![active[0].id.clone()]))
            .await,
        Err(AutomationServiceError::AlreadyStarted)
    );
    assert_eq!(
        fixture
            .service
            .active_runs(SERVER, &long.id)
            .await
            .unwrap()
            .len(),
        1
    );
    // 已经记成开始的定时计划时间：移不出，返回它（移出接口据此报「已经开始」）
    assert_eq!(
        sealantern_feature::server::automation::store::mark_removed(
            &database,
            &task_id,
            &[minute(3)]
        )
        .await
        .unwrap(),
        vec![minute(3)]
    );
    fixture.cancel_current(&long.id).await;
}

/// 新建、重新启用、改定时之后的第一轮就有定时进了队列：重设进度和这一轮的进度按先后写，
/// 重设不会把刚记下的「待开始」清掉；这时退出，重新启动后照样按规则处理。
#[tokio::test]
async fn a_reset_does_not_drop_a_queued_time_from_the_first_round() {
    for case in ["new", "re-enabled", "rescheduled"] {
        let root = temp_root("first-round");
        let _cleanup = TempRoot(root.clone());
        let first = Fixture::at(&root, true).await;
        first.host().set_running(true);
        // 先有一次手动执行在跑（等 30 秒），到期的定时只能排队
        let mut every_second = draft(vec![wait("w", 30)]);
        every_second.trigger = AutomationTrigger::Schedule {
            cron_expression: if case == "rescheduled" {
                "0 0 4 1 1 *".into()
            } else {
                "* * * * * *".into()
            },
        };
        every_second.settings.when_running = WhenRunning::Queue;
        every_second.settings.rate_limit_per_minute = 60;
        every_second.enabled = case != "re-enabled";
        let task = first.service.create(every_second.clone()).await.unwrap();
        match case {
            "re-enabled" => {
                first
                    .service
                    .set_enabled(SERVER, &task.id, true)
                    .await
                    .unwrap();
            }
            "rescheduled" => {
                let mut changed = every_second.clone();
                changed.trigger =
                    AutomationTrigger::Schedule { cron_expression: "* * * * * *".into() };
                first
                    .service
                    .update(SERVER, &task.id, changed, None)
                    .await
                    .unwrap();
            }
            _ => {}
        }
        first.service.run_now(SERVER, &task.id).await.unwrap();
        tokio::time::sleep(Duration::from_millis(1200)).await;
        first.service.fire_due(chrono::Utc::now()).await;
        let queued: Vec<_> = first
            .service
            .active_runs(SERVER, &task.id)
            .await
            .unwrap()
            .iter()
            .filter_map(|run| run.trigger.planned_at)
            .collect();
        assert!(!queued.is_empty(), "{case}: 应该有定时进了队列");
        assert_eq!(pending_rows(&first, &task.id).await, queued, "{case}");
        std::mem::forget(first);

        // 退出后马上重新启动：排着的照样处理（晚不到一分钟，照常触发）
        let second = restarted(&root).await;
        second.service.reload_all().await.unwrap();
        let carried = second
            .service
            .runtime
            .lock()
            .await
            .tasks
            .get(&key(&task.id))
            .unwrap()
            .carried
            .clone();
        assert_eq!(carried, queued, "{case}");
    }
}

/// 软件启动时读不出某个任务的历史（处理进度）：不当成没有历史，这个任务先不读进来，别的照常；
/// 读得出了再读进来，接着从记下的进度算（停机期间的照样补跑、记错过）。
#[tokio::test]
async fn a_task_whose_history_cannot_be_read_waits_instead_of_starting_over() {
    let root = temp_root("cold-read");
    let _cleanup = TempRoot(root.clone());
    let settings = AutomationSettings {
        catch_up: true,
        catch_up_limit: 1,
        ..AutomationSettings::default()
    };
    let (first, task_id, base) =
        exit_scenario(&root, settings, vec![command("a1", "say hi", WhenUnmet::Skip)]).await;
    let other = first
        .service
        .create(on_event(matcher(AutomationEventKind::ServerStarted), vec![say("o", "other")]))
        .await
        .unwrap();
    std::mem::forget(first);

    let second = Fixture::at(&root, false).await;
    sql(&second, "ALTER TABLE automation_planned RENAME TO automation_planned_away").await;
    second.service.reload_all().await.unwrap();
    {
        let runtime = second.service.runtime.lock().await;
        assert!(!runtime.tasks.contains_key(&key(&task_id)), "读不出历史的先不读进来");
        assert!(runtime.tasks.contains_key(&key(&other.id)), "别的任务照常");
    }
    sql(&second, "ALTER TABLE automation_planned_away RENAME TO automation_planned").await;
    second.service.reload_all().await.unwrap();
    let checked = second
        .service
        .runtime
        .lock()
        .await
        .tasks
        .get(&key(&task_id))
        .unwrap()
        .checked_until;
    assert_eq!(checked, base, "接着记下的进度算，不是从现在算");
}

/// 只有「记成待开始」写不进去（别的都正常）：这次不排队，这一段的进度不越过它；好了以后
/// 下一次处理时照常排上、执行一次。
#[tokio::test]
async fn a_queued_time_that_cannot_be_marked_pending_is_retried_not_skipped() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let settings = AutomationSettings {
        when_running: WhenRunning::Queue,
        ..AutomationSettings::default()
    };
    let (task_id, base) = restart_after_gap_with(
        &fixture,
        settings,
        vec![command("a1", "say hi", WhenUnmet::Skip), wait("w", 2)],
    )
    .await;
    let minute = |m: i64| base + chrono::Duration::minutes(m);
    // 第 1 分钟准点开始
    fixture
        .service
        .fire_due(minute(1) + chrono::Duration::seconds(5))
        .await;
    let refusing =
        refuse(&fixture, "no_pending", "automation_planned", "NEW.state = 'pending'").await;
    // 第 2 分钟到期时第 1 分钟还在执行：要排队，但记不下「待开始」
    let at = minute(2) + chrono::Duration::seconds(1);
    fixture.service.fire_due(at).await;
    assert!(saved_checkpoint(&fixture, &task_id).await.unwrap() < minute(2), "进度不越过它");
    assert_eq!(
        fixture
            .service
            .active_runs(SERVER, &task_id)
            .await
            .unwrap()
            .len(),
        1
    );
    allow(refusing, "no_pending").await;
    fixture.service.fire_due(at).await;
    fixture.settle(&task_id).await;
    let sent = fixture.host().sent_per_planned();
    assert_eq!(sent.get(&(task_id.clone(), minute(2))), Some(&1), "{sent:?}");
    assert!(saved_checkpoint(&fixture, &task_id).await.unwrap() >= minute(2));
}

/// 写下执行记录是执行的一部分：手动、事件、定时都一样，写不下就一步都不做。手动立即执行
/// 等写入结果再回答，写不下明确报错，不说「已开始」；排得进队的照样返回「已排队」。
#[tokio::test]
async fn every_run_is_recorded_before_it_does_anything() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let mut manual = draft(vec![say("a", "manual"), wait("w", 2)]);
    manual.settings.when_running = WhenRunning::Queue;
    let manual = fixture.service.create(manual).await.unwrap();
    let event = fixture
        .service
        .create(on_event(matcher(AutomationEventKind::ServerStarted), vec![say("e", "event")]))
        .await
        .unwrap();

    let refusing = refuse(&fixture, "no_runs", "automation_runs", "NEW.status = 'running'").await;
    assert_eq!(
        fixture.service.run_now(SERVER, &manual.id).await,
        Err(AutomationServiceError::RecordFailed)
    );
    assert_eq!(
        fixture
            .service
            .trigger(
                &key(&event.id),
                super::engine::event_trigger(
                    AutomationEventKind::ServerStarted,
                    Default::default()
                ),
                TriggerMode::Auto,
                None
            )
            .await,
        Err(AutomationServiceError::RecordFailed)
    );
    fixture.settle(&manual.id).await;
    fixture.settle(&event.id).await;
    assert!(fixture.host().commands().is_empty(), "写不下就不执行");
    assert_eq!(fixture.run_count(&event.id).await, 0);
    allow(refusing, "no_runs").await;

    // 写得下：开始了才回答「已开始」；在执行时再点，排上队回答「已排队」
    assert_eq!(
        fixture.service.run_now(SERVER, &manual.id).await.unwrap(),
        RunNowOutcome::Started
    );
    assert_eq!(fixture.host().commands(), vec!["say manual"]);
    assert_eq!(
        fixture.service.run_now(SERVER, &manual.id).await.unwrap(),
        RunNowOutcome::Queued
    );
    fixture.settle(&manual.id).await;
}

/// 最后一个名额是排队占的（排上就因次数用完自动停用）：退出后重新启动，已经占了名额、
/// 没开始的定时项照样按原计划时间处理，和普通排队一样——晚不到一分钟照常触发，晚了一分钟
/// 以上按补跑开关和次数补，其余记错过。任务保持停用，不接受新的自动触发，不重新计数；
/// 用户移出的不再补，已经开始的中断后不再执行。用户自己停用的不算。
#[tokio::test]
async fn queued_runs_holding_the_last_runs_survive_a_restart() {
    // (重启时距最后一个排队的计划时间多久, 补跑次数, 总次数, 移出第几个排队的) → 期望执行的分钟
    struct Case {
        restart_after: i64,
        catch_up: Option<u32>,
        max_runs: u32,
        remove: Option<i64>,
        user_stop: bool,
        run: Vec<i64>,
        missed: Vec<i64>,
    }
    let cases = [
        // 晚不到一分钟：照常触发，即使没开补跑
        Case {
            restart_after: 30,
            catch_up: None,
            max_runs: 2,
            remove: None,
            user_stop: false,
            run: vec![2],
            missed: vec![],
        },
        // 晚了一分钟以上、没开补跑：记错过
        Case {
            restart_after: 90,
            catch_up: None,
            max_runs: 2,
            remove: None,
            user_stop: false,
            run: vec![],
            missed: vec![2],
        },
        // 两个排着、补跑 1 次：补最近的，另一个记错过
        Case {
            restart_after: 90,
            catch_up: Some(1),
            max_runs: 3,
            remove: None,
            user_stop: false,
            run: vec![3],
            missed: vec![2],
        },
        // 停用后用户只改了补跑次数（3 改成 1，不是启停、次数）：照旧算因次数用完停用，
        // 按新的补跑次数处理
        Case {
            restart_after: 90,
            catch_up: Some(3),
            max_runs: 3,
            remove: None,
            user_stop: false,
            run: vec![3],
            missed: vec![2],
        },
        // 用户移出了一个：只处理另一个
        Case {
            restart_after: 30,
            catch_up: Some(3),
            max_runs: 3,
            remove: Some(2),
            user_stop: false,
            run: vec![3],
            missed: vec![],
        },
        // 用户自己停用：排着的都不处理
        Case {
            restart_after: 30,
            catch_up: Some(3),
            max_runs: 3,
            remove: None,
            user_stop: true,
            run: vec![],
            missed: vec![],
        },
    ];
    for (index, case) in cases.iter().enumerate() {
        let root = temp_root("last-quota");
        let _cleanup = TempRoot(root.clone());
        let settings = AutomationSettings {
            when_running: WhenRunning::Queue,
            queue_limit: 5,
            catch_up: case.catch_up.is_some(),
            catch_up_limit: case.catch_up.unwrap_or(1),
            max_runs: Some(case.max_runs),
            ..AutomationSettings::default()
        };
        let actions = vec![command("a1", "say hi", WhenUnmet::Skip), wait("w", 30)];
        let (first, task_id, base) = exit_scenario(&root, settings, actions).await;
        let minute = |m: i64| base + chrono::Duration::minutes(m);
        for m in 1..i64::from(case.max_runs) + 1 {
            first
                .service
                .fire_due(minute(m) + chrono::Duration::seconds(1))
                .await;
        }
        let last = i64::from(case.max_runs);
        // 最后一个名额排上了：因次数用完自动停用
        assert!(!task_entries(&first.dir).await[0].enabled, "case {index}");
        if let Some(m) = case.remove {
            let id = first
                .service
                .active_runs(SERVER, &task_id)
                .await
                .unwrap()
                .into_iter()
                .find(|run| run.trigger.planned_at == Some(minute(m)))
                .unwrap()
                .id;
            first
                .service
                .dequeue(SERVER, &task_id, DequeueTarget::Runs(vec![id]))
                .await
                .unwrap();
        }
        if case.user_stop {
            first
                .service
                .set_enabled(SERVER, &task_id, false)
                .await
                .unwrap();
        }
        if index == 3 {
            let mut edited = first
                .service
                .get(SERVER, &task_id)
                .await
                .unwrap()
                .unwrap()
                .draft;
            edited.settings.catch_up_limit = 1;
            first
                .service
                .update(SERVER, &task_id, edited, None)
                .await
                .unwrap();
        }
        let sent_before = first.host().sent_per_planned();
        std::mem::forget(first);

        let second = restarted(&root).await;
        second.service.reload_all().await.unwrap();
        let now = minute(last) + chrono::Duration::seconds(case.restart_after);
        second.service.fire_due(now).await;
        second.due_settled().await;
        commands_reach(&second, case.run.len()).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        // 之后到期的不再处理（保持停用，不接受新的自动触发）
        second
            .service
            .fire_due(now + chrono::Duration::minutes(2))
            .await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        let sent = second.host().sent_per_planned();
        let ran: Vec<i64> = (1..=last + 3)
            .filter(|m| sent.contains_key(&(task_id.clone(), minute(*m))))
            .collect();
        assert_eq!(ran, case.run, "case {index}: {sent:?}");
        assert!(sent.values().all(|count| *count == 1), "case {index}");
        assert_eq!(sent_before.get(&(task_id.clone(), minute(1))), Some(&1));
        let runs = all_runs(&second, &task_id).await;
        let missed: Vec<_> = runs
            .iter()
            .filter(|run| run.status == RunStatus::Missed)
            .flat_map(missed_times)
            .collect();
        assert_eq!(
            missed,
            case.missed.iter().map(|m| minute(*m)).collect::<Vec<_>>(),
            "case {index}"
        );
        let view = second.service.get(SERVER, &task_id).await.unwrap().unwrap();
        assert!(!view.draft.enabled, "case {index}: 保持停用");
        assert_eq!(view.run_count, 1 + case.run.len() as u32, "case {index}: 不重新计数");
        let active = second.service.active_runs(SERVER, &task_id).await.unwrap();
        if let Some(run) = active.first() {
            second.service.cancel(SERVER, &task_id, &run.id).await.ok();
        }
    }
}

/// 最后的名额刚排上、自动停用已经写下（任务文件停用、标上因次数用完停用），这一段的进度却没
/// 写下（突然退出、写失败）：库里检查到的时间点还在这些计划时间之前。重新启动后，已经入队、
/// 没移出、没开始的照样处理（多个也一样），各一次；保持停用、不重新计数、没有新的自动触发。
#[tokio::test]
async fn last_runs_queued_after_the_saved_checkpoint_survive_a_restart() {
    for max_runs in [2u32, 3] {
        let root = temp_root("quota-gap");
        let _cleanup = TempRoot(root.clone());
        let settings = AutomationSettings {
            when_running: WhenRunning::Queue,
            queue_limit: 5,
            catch_up: true,
            catch_up_limit: 5,
            max_runs: Some(max_runs),
            ..AutomationSettings::default()
        };
        let actions = vec![command("a1", "say hi", WhenUnmet::Skip), wait("w", 30)];
        let (first, task_id, base) = exit_scenario(&root, settings, actions).await;
        let minute = |m: i64| base + chrono::Duration::minutes(m);
        let last = i64::from(max_runs);
        first
            .service
            .fire_due(minute(1) + chrono::Duration::seconds(1))
            .await;
        let saved = saved_checkpoint(&first, &task_id).await.unwrap();
        assert!(saved < minute(2));
        // 之后的进度都写不下（检查到的时间点不变），别的照常写
        let database = sealantern_feature::server::open_instance_database(&first.dir)
            .await
            .unwrap();
        database
            .execute(
                "CREATE TEMP TRIGGER no_progress BEFORE UPDATE OF checked_until \
                 ON automation_task_state BEGIN SELECT RAISE(ABORT, 'refused by test'); END",
                Vec::<sealantern_infra::persistence::SqlValue>::new(),
            )
            .await
            .unwrap();
        for m in 2..=last {
            first
                .service
                .fire_due(minute(m) + chrono::Duration::seconds(1))
                .await;
            first.due_settled().await;
        }
        // 最后的名额都排上了，自动停用写下了，进度没写下
        assert!(!task_entries(&first.dir).await[0].enabled);
        assert_eq!(saved_checkpoint(&first, &task_id).await, Some(saved));
        let queued: Vec<_> = (2..=last).map(minute).collect();
        let pending: Vec<_> = database
            .query(
                "SELECT planned_at FROM automation_planned WHERE state = 'pending' ORDER BY planned_at",
                Vec::<sealantern_infra::persistence::SqlValue>::new(),
                |row| row.get::<_, i64>(0),
            )
            .await
            .unwrap();
        assert_eq!(
            pending,
            queued
                .iter()
                .map(|at| at.timestamp_millis())
                .collect::<Vec<_>>()
        );
        // 退出（同一个进程里测试共用数据库连接：拒绝写进度的临时触发器去掉，像重新打开一样）
        database
            .execute(
                "DROP TRIGGER no_progress",
                Vec::<sealantern_infra::persistence::SqlValue>::new(),
            )
            .await
            .unwrap();
        drop(database);
        std::mem::forget(first);

        let second = restarted(&root).await;
        second.service.reload_all().await.unwrap();
        let now = minute(last) + chrono::Duration::seconds(30);
        second.service.fire_due(now).await;
        second.due_settled().await;
        commands_reach(&second, 1).await;
        // 一个一个执行完（每次等 30 秒太久：发了命令就取消，接着下一个）
        let mut cancelled = std::collections::HashSet::new();
        for _ in 0..1000 {
            let active = second.service.active_runs(SERVER, &task_id).await.unwrap();
            if active.is_empty() {
                break;
            }
            let sent = second.host().sent_per_planned();
            for run in active.iter().filter(|run| run.status == RunStatus::Running) {
                let at = run.trigger.planned_at.unwrap();
                if sent.contains_key(&(task_id.clone(), at)) && cancelled.insert(run.id.clone()) {
                    second
                        .service
                        .cancel(SERVER, &task_id, &run.id)
                        .await
                        .unwrap();
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        second.settle(&task_id).await;
        // 再到期几次：不会再执行
        second
            .service
            .fire_due(now + chrono::Duration::minutes(3))
            .await;
        second.settle(&task_id).await;
        let sent = second.host().sent_per_planned();
        for at in &queued {
            assert_eq!(sent.get(&(task_id.clone(), *at)), Some(&1), "max {max_runs}: {sent:?}");
        }
        assert_eq!(sent.len(), queued.len(), "max {max_runs}: {sent:?}");
        let view = second.service.get(SERVER, &task_id).await.unwrap().unwrap();
        assert!(!view.draft.enabled);
        assert_eq!(view.run_count, max_runs, "不多不少，用的是原来占的名额");
    }
}

/// 「因次数用完停用」的标记写不进去：不改任务文件、不停用（和文件写不进去一样，次数已满，
/// 自动触发照样被忽略）。不会出现文件停用了、库里却当成用户停用的样子；退出后重新启动，
/// 占了名额的照样处理，只执行一次。
#[tokio::test]
async fn an_auto_disable_whose_mark_cannot_be_written_leaves_the_task_enabled() {
    let root = temp_root("quota-mark");
    let _cleanup = TempRoot(root.clone());
    let settings = AutomationSettings {
        when_running: WhenRunning::Queue,
        queue_limit: 5,
        catch_up: true,
        catch_up_limit: 5,
        max_runs: Some(2),
        ..AutomationSettings::default()
    };
    let actions = vec![command("a1", "say hi", WhenUnmet::Skip), wait("w", 30)];
    let (first, task_id, base) = exit_scenario(&root, settings, actions).await;
    let minute = |m: i64| base + chrono::Duration::minutes(m);
    first
        .service
        .fire_due(minute(1) + chrono::Duration::seconds(1))
        .await;
    let database = sealantern_feature::server::open_instance_database(&first.dir)
        .await
        .unwrap();
    database
        .execute(
            "CREATE TEMP TRIGGER no_mark BEFORE UPDATE OF quota_stopped ON automation_task_state \
             WHEN NEW.quota_stopped = 1 BEGIN SELECT RAISE(ABORT, 'refused by test'); END",
            Vec::<sealantern_infra::persistence::SqlValue>::new(),
        )
        .await
        .unwrap();
    first
        .service
        .fire_due(minute(2) + chrono::Duration::seconds(1))
        .await;
    first.due_settled().await;
    assert!(task_entries(&first.dir).await[0].enabled, "标不上就不停用");
    database
        .execute("DROP TRIGGER no_mark", Vec::<sealantern_infra::persistence::SqlValue>::new())
        .await
        .unwrap();
    drop(database);
    std::mem::forget(first);

    let second = restarted(&root).await;
    second.service.reload_all().await.unwrap();
    second
        .service
        .fire_due(minute(2) + chrono::Duration::seconds(30))
        .await;
    second.due_settled().await;
    commands_reach(&second, 1).await;
    let sent = second.host().sent_per_planned();
    assert_eq!(sent.get(&(task_id.clone(), minute(2))), Some(&1), "{sent:?}");
    assert_eq!(sent.len(), 1, "{sent:?}");
    if let Some(run) = second
        .service
        .active_runs(SERVER, &task_id)
        .await
        .unwrap()
        .first()
    {
        second.service.cancel(SERVER, &task_id, &run.id).await.ok();
    }
    second.settle(&task_id).await;
    // 用完了名额：这次照常自动停用
    assert!(!task_entries(&second.dir).await[0].enabled);
    assert_eq!(second.run_count(&task_id).await, 2);
}

/// 自动停用先标上「因次数用完停用」，再改任务文件，最后记下看到的停用。中途退出的各个样子，
/// 重新启动后都不丢已经占了名额的；而用户在软件关着时自己停用的，排着的照旧不处理。
#[tokio::test]
async fn every_step_of_an_auto_disable_survives_an_exit_but_a_user_stop_does_not() {
    // (标记, 任务文件启用着, 上次看到启用着, 期望执行)
    let cases = [
        // 标记写了、文件也改成停用，还没记下看到的停用
        (true, false, true, true),
        // 只写了标记，文件还是启用：照普通启用的任务算
        (true, true, true, true),
        // 用户在软件关着时自己停用（没有标记）：不处理
        (false, false, true, false),
    ];
    for (index, (marked, file_enabled, seen_enabled, runs)) in cases.into_iter().enumerate() {
        let root = temp_root("quota-steps");
        let _cleanup = TempRoot(root.clone());
        let settings = AutomationSettings {
            when_running: WhenRunning::Queue,
            queue_limit: 5,
            catch_up: true,
            catch_up_limit: 5,
            max_runs: Some(2),
            ..AutomationSettings::default()
        };
        let actions = vec![command("a1", "say hi", WhenUnmet::Skip), wait("w", 30)];
        let (first, task_id, base) = exit_scenario(&root, settings, actions).await;
        let minute = |m: i64| base + chrono::Duration::minutes(m);
        first
            .service
            .fire_due(minute(1) + chrono::Duration::seconds(1))
            .await;
        first
            .service
            .fire_due(minute(2) + chrono::Duration::seconds(1))
            .await;
        assert!(!task_entries(&first.dir).await[0].enabled);
        // 退回到中途退出时的样子
        sql(
            &first,
            &format!(
                "UPDATE automation_task_state SET quota_stopped = {}, seen_enabled = {}",
                i64::from(marked),
                i64::from(seen_enabled)
            ),
        )
        .await;
        if file_enabled {
            first
                .edit_file(&task_id, |entry| entry.enabled = true)
                .await;
        }
        std::mem::forget(first);

        let second = restarted(&root).await;
        second.service.reload_all().await.unwrap();
        second
            .service
            .fire_due(minute(2) + chrono::Duration::seconds(30))
            .await;
        second.due_settled().await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        let sent = second.host().sent_per_planned();
        assert_eq!(
            sent.get(&(task_id.clone(), minute(2))).copied(),
            runs.then_some(1),
            "case {index}: {sent:?}"
        );
        assert_eq!(sent.len(), usize::from(runs), "case {index}: {sent:?}");
        if let Some(run) = second
            .service
            .active_runs(SERVER, &task_id)
            .await
            .unwrap()
            .first()
        {
            second.service.cancel(SERVER, &task_id, &run.id).await.ok();
        }
        second.settle(&task_id).await;
        assert!(
            !second
                .service
                .get(SERVER, &task_id)
                .await
                .unwrap()
                .unwrap()
                .draft
                .enabled
        );
    }
}

// ---------------------------------------------------------------- 恢复备份

/// 恢复备份前停下这台服务器的自动任务：正在执行的取消（记录写完、不再发后面的命令）、排队的
/// 移出，恢复期间不开始新的；别的服务器照常。用真的备份和恢复，恢复后的数据库里没有一直
/// 「执行中」的记录；恢复完重新读，照常执行。
#[tokio::test]
async fn restoring_a_backup_stops_this_servers_tasks_first() {
    use sealantern_contract::backup::{BackupFormat, CompressionLevel, CreateBackupRequest};
    const OTHER: &str = "other";
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let layout_root = fixture
        .dir
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("layout");
    std::fs::create_dir_all(&layout_root).unwrap();
    let layout = sealantern_infra::platform::AppLayout::new(&layout_root, None);
    std::fs::create_dir_all(fixture.dir.join("world")).unwrap();
    std::fs::write(fixture.dir.join("world/level.dat"), b"old").unwrap();
    let backup = sealantern_feature::backup::create_backup(
        CreateBackupRequest {
            server_id: SERVER.into(),
            contents: vec![BackupContentType::World],
            format: BackupFormat::Zip,
            compression_level: CompressionLevel::Low,
            name: None,
        },
        fixture.dir.clone(),
        layout.clone(),
        |_| true,
    )
    .await
    .unwrap();

    let other_dir = fixture.dir.parent().unwrap().join(OTHER);
    std::fs::create_dir_all(&other_dir).unwrap();
    InstanceService::create(fixture.service.instance.as_ref(), spec_for(OTHER, other_dir))
        .await
        .unwrap();
    let mut on_other = draft(vec![command("o", "say other", WhenUnmet::Skip)]);
    on_other.server_id = OTHER.into();
    let on_other = fixture.service.create(on_other).await.unwrap();

    let mut slow = draft(vec![say("a", "one"), wait("w", 30), say("b", "two")]);
    slow.settings.when_running = WhenRunning::Queue;
    let task = fixture.service.create(slow).await.unwrap();
    assert_eq!(fixture.service.run_now(SERVER, &task.id).await.unwrap(), RunNowOutcome::Started);
    fixture.first_step_started(&task.id).await;
    assert_eq!(fixture.service.run_now(SERVER, &task.id).await.unwrap(), RunNowOutcome::Queued);

    let asked = std::time::Instant::now();
    let pause = fixture.service.pause_for_restore(SERVER).await;
    // 不用等 30 秒的等待走完
    assert!(asked.elapsed() < Duration::from_secs(5), "{:?}", asked.elapsed());
    assert!(
        fixture
            .service
            .active_runs(SERVER, &task.id)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        fixture.service.run_now(SERVER, &task.id).await,
        Err(AutomationServiceError::ServerRestoring)
    );
    assert_eq!(
        fixture
            .service
            .trigger(&key(&task.id), schedule_trigger(), TriggerMode::Auto, None)
            .await
            .unwrap(),
        Accepted::Ignored
    );
    // 别的服务器照常
    assert_eq!(
        fixture.service.run_now(OTHER, &on_other.id).await.unwrap(),
        RunNowOutcome::Started
    );

    let restored = sealantern_feature::backup::restore_backup(
        backup.id,
        SERVER.into(),
        fixture.dir.clone(),
        layout,
        |_| true,
    )
    .await;
    fixture.service.reload_after_restore(SERVER).await;
    drop(pause);
    restored.unwrap();
    assert_eq!(std::fs::read(fixture.dir.join("world/level.dat")).unwrap(), b"old");

    let run = fixture.only_run(&task.id).await;
    assert_eq!(run.status, RunStatus::Cancelled, "{run:?}");
    // 写明是因为恢复备份取消的，和手动取消区分
    assert_eq!(run.error.as_ref().unwrap().message.code, "cancelled_for_restore");
    assert_eq!(fixture.host().commands(), vec!["say one"]);

    // 恢复完照常执行
    assert_eq!(fixture.service.run_now(SERVER, &task.id).await.unwrap(), RunNowOutcome::Started);
    fixture.cancel_current(&task.id).await;
    fixture.settle(&task.id).await;
    let runs = fixture
        .service
        .task_runs(SERVER, &task.id, None, 10)
        .await
        .unwrap()
        .runs;
    assert_eq!(runs.len(), 2);
    assert!(runs.iter().all(|run| run.status != RunStatus::Running));
}

/// 「先停服务器、备份、再启动」正在备份时要恢复这台服务器的备份：备份照常写完，但不再把服务器
/// 启动回来（恢复优先，不然恢复会因为服务器在运行而做不成）；这次记成因恢复备份取消。
/// 手动取消的照旧只是「已取消」，不带原因。
#[tokio::test]
async fn a_restore_waits_for_an_ongoing_backup_but_the_server_is_not_started_again() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    fixture
        .host()
        .backup_waits
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let task = fixture
        .service
        .create(draft(vec![backup(BackupWhenRunning::StopAndResume)]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    wait_cancellable(&fixture, &task.id, false).await;
    assert_eq!(fixture.host().calls(), vec!["stop"]);

    let service = fixture.service.clone();
    let pausing = tokio::spawn(async move { service.pause_for_restore(SERVER).await });
    while !fixture.service.is_restoring(SERVER) {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // 恢复在等这次执行结束；备份写完
    fixture.host().backup_release.notify_one();
    let pause = tokio::time::timeout(Duration::from_secs(5), pausing)
        .await
        .expect("恢复等到备份写完就能开始")
        .unwrap();
    assert_eq!(fixture.host().calls(), vec!["stop", "backup"]);
    assert!(!fixture.host().is_running(SERVER).await.unwrap(), "不再启动服务器");
    fixture.service.reload_after_restore(SERVER).await;
    drop(pause);

    let run = fixture.only_run(&task.id).await;
    assert_eq!(run.status, RunStatus::Cancelled, "{run:?}");
    assert_eq!(run.error.as_ref().unwrap().message.code, "cancelled_for_restore");
    let step = &run.steps[0];
    assert_eq!(step.status, StepStatus::Succeeded);
    assert_eq!(step.message.as_ref().unwrap().code, "backup_done_not_resumed");
    assert!(fixture.host().commands().is_empty());

    // 手动取消：还是只有「已取消」
    fixture
        .host()
        .backup_waits
        .store(false, std::sync::atomic::Ordering::Relaxed);
    let waiting = fixture
        .service
        .create(draft(vec![wait("w", 30)]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &waiting.id).await.unwrap();
    fixture.first_step_started(&waiting.id).await;
    fixture.cancel_current(&waiting.id).await;
    fixture.settle(&waiting.id).await;
    let cancelled = fixture.only_run(&waiting.id).await;
    assert_eq!(cancelled.status, RunStatus::Cancelled);
    assert_eq!(cancelled.error, None);
}

/// 收到恢复请求、还在检查和解出备份时，「停服务器、备份、再启动」备份写完了：先不开服，等
/// 检查结果。检查通过（恢复开始）就不开服，这次记成因恢复备份取消；检查不通过（坏包）照常开服，
/// 任务不受影响。检查先完成、备份后写完时也一样不开服。都不会互相等住。
#[tokio::test]
async fn automatic_starts_wait_for_a_pending_restore_check() {
    async fn backing_up(fixture: &Fixture) -> String {
        fixture.host().set_running(true);
        fixture
            .host()
            .backup_waits
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let task = fixture
            .service
            .create(draft(vec![backup(BackupWhenRunning::StopAndResume)]))
            .await
            .unwrap();
        fixture.service.run_now(SERVER, &task.id).await.unwrap();
        wait_cancellable(fixture, &task.id, false).await;
        task.id
    }
    let step_message = |run: &AutomationRun| run.steps[0].message.as_ref().unwrap().code.clone();

    // 备份先写完，检查后通过
    let fixture = Fixture::new(false).await;
    let task = backing_up(&fixture).await;
    let request = fixture.service.request_restore(SERVER).await;
    fixture.host().backup_release.notify_one();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fixture.host().calls(), vec!["stop", "backup"], "等检查结果，先不开服");
    let pause =
        tokio::time::timeout(Duration::from_secs(5), fixture.service.pause_for_restore(SERVER))
            .await
            .expect("不会互相等住");
    assert_eq!(fixture.host().calls(), vec!["stop", "backup"]);
    let run = fixture.only_run(&task).await;
    assert_eq!(run.error.as_ref().unwrap().message.code, "cancelled_for_restore");
    assert_eq!(step_message(&run), "backup_done_not_resumed");
    fixture.service.reload_after_restore(SERVER).await;
    drop(pause);
    drop(request);

    // 检查先通过（停任务），备份后写完
    let fixture = Fixture::new(false).await;
    let task = backing_up(&fixture).await;
    let request = fixture.service.request_restore(SERVER).await;
    let service = fixture.service.clone();
    let pausing = tokio::spawn(async move { service.pause_for_restore(SERVER).await });
    while !fixture.service.is_restoring(SERVER) {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    fixture.host().backup_release.notify_one();
    let pause = tokio::time::timeout(Duration::from_secs(5), pausing)
        .await
        .expect("不会互相等住")
        .unwrap();
    assert_eq!(fixture.host().calls(), vec!["stop", "backup"]);
    assert_eq!(step_message(&fixture.only_run(&task).await), "backup_done_not_resumed");
    drop(pause);
    drop(request);

    // 坏包：检查不通过，放掉请求后照常开服，执行照常成功
    let fixture = Fixture::new(false).await;
    let task = backing_up(&fixture).await;
    let request = fixture.service.request_restore(SERVER).await;
    fixture.host().backup_release.notify_one();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fixture.host().calls(), vec!["stop", "backup"]);
    drop(request);
    fixture.settle(&task).await;
    assert_eq!(fixture.host().calls(), vec!["stop", "backup", "start"]);
    let run = fixture.only_run(&task).await;
    assert_eq!(run.status, RunStatus::Succeeded);
    assert_eq!(step_message(&run), "backup_done_resumed");

    // 「启动服务器」在等检查结果时可以取消，取消了不开服
    let fixture = Fixture::new(false).await;
    let start = fixture
        .service
        .create(draft(vec![AutomationAction::Start {
            id: "s".into(),
            wait_ready: false,
            timeout_seconds: 30,
            when_unmet: WhenUnmet::Fail,
        }]))
        .await
        .unwrap();
    let request = fixture.service.request_restore(SERVER).await;
    fixture.service.run_now(SERVER, &start.id).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    fixture.cancel_current(&start.id).await;
    fixture.settle(&start.id).await;
    assert!(fixture.host().calls().is_empty());
    let run = fixture.only_run(&start.id).await;
    assert_eq!((run.status, run.error), (RunStatus::Cancelled, None));
    drop(request);
}

/// 恢复失败也要放开，之后照常执行。
#[tokio::test]
async fn a_failed_restore_still_lets_tasks_run_again() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let task = fixture
        .service
        .create(draft(vec![say("a", "one")]))
        .await
        .unwrap();
    {
        let _pause = fixture.service.pause_for_restore(SERVER).await;
        assert_eq!(
            fixture.service.run_now(SERVER, &task.id).await,
            Err(AutomationServiceError::ServerRestoring)
        );
        // 恢复期间不能改这台服务器的任务（文件所在的目录马上要被换掉）
        assert_eq!(
            fixture
                .service
                .set_enabled(SERVER, &task.id, false)
                .await
                .map(|_| ()),
            Err(AutomationServiceError::ServerRestoring)
        );
        // 恢复失败：照样重新读，再放开
        fixture.service.reload_after_restore(SERVER).await;
    }
    assert_eq!(fixture.service.run_now(SERVER, &task.id).await.unwrap(), RunNowOutcome::Started);
    fixture.settle(&task.id).await;
    assert_eq!(fixture.host().commands(), vec!["say one"]);
}

// ---------------------------------------------------------------- 桌面通知动作

fn notify(id: &str, title: &str, message: &str) -> AutomationAction {
    AutomationAction::Notify {
        id: id.into(),
        title: title.into(),
        message: message.into(),
    }
}

/// 没有桌面（独立服务端）时「桌面通知」记为跳过，不发提醒。
#[tokio::test]
async fn notify_is_skipped_without_a_desktop() {
    let fixture = Fixture::without_desktop().await;
    let mut notices = fixture.notices();
    let task = fixture
        .service
        .create(draft(vec![notify("a1", "标题", "正文")]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.settle(&task.id).await;
    let run = fixture.only_run(&task.id).await;
    assert_eq!(run.status, RunStatus::SucceededWithSkips);
    assert_eq!(run.steps[0].message.as_ref().unwrap().code, "notify_unavailable");
    assert!(notices.try_recv().is_err());
}

#[tokio::test]
async fn notify_action_sends_a_message_notice() {
    let fixture = Fixture::new(false).await;
    let mut notices = fixture.notices();
    let mut welcome = draft(vec![notify("a1", "欢迎 {player}", "来自 {ip}\n{unknown}")]);
    welcome.trigger = AutomationTrigger::Event(matcher(AutomationEventKind::PlayerLogin));
    let task = fixture.service.create(welcome).await.unwrap();
    let mut trigger = super::engine::event_trigger(
        AutomationEventKind::PlayerLogin,
        [
            ("player".to_owned(), "Ste\nve".to_owned()),
            ("ip".to_owned(), "1.2.3.4".to_owned()),
        ]
        .into(),
    );
    trigger.kind = RunTriggerKind::Event;
    fixture
        .service
        .trigger(&key(&task.id), trigger, TriggerMode::Auto, None)
        .await
        .unwrap();
    fixture.settle(&task.id).await;

    let run = fixture.only_run(&task.id).await;
    assert_eq!(run.status, RunStatus::Succeeded);
    let notice = notices.try_recv().unwrap();
    // 总是想要系统通知；发哪种由宿主决定
    assert!(notice.wants_system());
    let AutomationNotice::Message { title, body, run_id, .. } = &notice else {
        panic!("expected a message notice, got {notice:?}");
    };
    // 变量里的换行去掉；正文自己的换行和不认识的变量原样保留
    assert_eq!((title.as_str(), body.as_str()), ("欢迎 Steve", "来自 1.2.3.4\n{unknown}"));
    // 点开时打开这次执行
    assert_eq!(run_id, &run.id);
    let target = OpenTarget::for_notice(&notice);
    assert_eq!(
        (target.run_id.as_deref(), target.at, target.view.as_str()),
        (Some(run.id.as_str()), None, "runs")
    );
    assert!(notices.try_recv().is_err(), "只发一条");
    assert!(
        fixture
            .host()
            .notes
            .lock()
            .unwrap()
            .iter()
            .any(|line| line.contains("桌面通知：欢迎 Steve"))
    );
}

// ---------------------------------------------------------------- 日程里的计划时间

fn schedule_draft(name: &str, cron_expression: &str) -> AutomationTaskDraft {
    let mut task = draft(vec![wait("a1", 1)]);
    task.name = name.into();
    task.trigger = AutomationTrigger::Schedule { cron_expression: cron_expression.into() };
    task
}

#[tokio::test]
async fn planned_times_follow_the_real_schedule() {
    let fixture = Fixture::new(false).await;
    // 自定义表达式（每天 3:30 和 15:30）也能算出来
    let custom = fixture
        .service
        .create(schedule_draft("自定义", "0 30 3,15 * * *"))
        .await
        .unwrap();
    let hourly = fixture
        .service
        .create(schedule_draft("每小时", "0 0 * * * *"))
        .await
        .unwrap();
    let mut disabled = schedule_draft("停用", "0 0 * * * *");
    disabled.enabled = false;
    fixture.service.create(disabled).await.unwrap();

    let now = chrono::Utc::now();
    let to = now + chrono::Duration::days(2);
    let planned = fixture
        .service
        .planned_between(SERVER, now - chrono::Duration::days(1), to)
        .await
        .unwrap();

    let times = |task_id: &str| -> Vec<chrono::DateTime<chrono::Utc>> {
        planned
            .iter()
            .filter(|p| p.task_id == task_id)
            .flat_map(|p| p.times.iter())
            .flat_map(|segment| {
                (0..segment.count).map(move |index| {
                    segment.start
                        + chrono::Duration::seconds(
                            i64::from(segment.step_seconds) * i64::from(index),
                        )
                })
            })
            .collect()
    };
    assert_eq!(times(&custom.id).len(), 4, "两天里每天两次");
    assert!(planned.iter().any(|p| p.task_name == "自定义"));
    let hourly_times = times(&hourly.id);
    assert!((47..=48).contains(&hourly_times.len()), "{}", hourly_times.len());
    // 每小时一次合成一段
    let hourly_segments = &planned
        .iter()
        .find(|p| p.task_id == hourly.id)
        .unwrap()
        .times;
    assert_eq!(hourly_segments.len(), 1);
    assert_eq!(planned.len(), 2, "停用的不算");
    // 从现在算起
    assert!(hourly_times.iter().all(|at| *at > now && *at < to));
}

/// 从将来某一刻开始的区间包含起点那一刻（R3）。
#[tokio::test]
async fn planned_times_include_the_start_of_a_future_range() {
    let fixture = Fixture::new(false).await;
    let hourly = fixture
        .service
        .create(schedule_draft("每小时", "0 0 * * * *"))
        .await
        .unwrap();
    let now = chrono::Utc::now();
    let from = (now + chrono::Duration::days(1))
        .with_minute(0)
        .and_then(|at| at.with_second(0))
        .and_then(|at| at.with_nanosecond(0))
        .unwrap();
    let planned = fixture
        .service
        .planned_between(SERVER, from, from + chrono::Duration::days(1))
        .await
        .unwrap();
    let segment = planned
        .iter()
        .find(|p| p.task_id == hourly.id)
        .unwrap()
        .times[0];
    assert_eq!(segment.start, from);
    assert_eq!(segment.count, 24);
}

#[tokio::test]
async fn planned_times_stop_at_the_remaining_run_count() {
    let fixture = Fixture::new(false).await;
    let mut limited = schedule_draft("限次", "0 0 * * * *");
    limited.settings.max_runs = Some(3);
    let task = fixture.service.create(limited).await.unwrap();
    fixture
        .service
        .trigger(&key(&task.id), schedule_trigger(), TriggerMode::Auto, None)
        .await
        .unwrap();
    fixture.settle(&task.id).await;

    let now = chrono::Utc::now();
    let planned = fixture
        .service
        .planned_between(SERVER, now, now + chrono::Duration::days(1))
        .await
        .unwrap();
    let count: u32 = planned
        .iter()
        .flat_map(|p| p.times.iter())
        .map(|segment| segment.count)
        .sum();
    assert_eq!(count, 2, "总共 3 次，已经执行过 1 次");
    // 明天的日程：今天会用完的那几次不算到明天（剩余次数从现在数起）
    let tomorrow = now + chrono::Duration::days(1);
    let planned = fixture
        .service
        .planned_between(SERVER, tomorrow, tomorrow + chrono::Duration::days(1))
        .await
        .unwrap();
    assert!(planned.is_empty());
}

// ---------------------------------------------------------------------------
// 判断、循环、设置变量、表达式
// ---------------------------------------------------------------------------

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

#[tokio::test]
async fn if_runs_the_matching_branch_and_records_the_values() {
    let (fixture, run) = run_once(vec![
        set("s", "n", "5"),
        when(
            "if",
            condition("{n}", CompareOp::Gt, "3"),
            vec![say("t", "大")],
            vec![say("f", "小")],
        ),
        say("after", "完"),
    ])
    .await;

    assert_eq!(fixture.host().commands(), vec!["say 大", "say 完"]);
    assert_eq!(run.status, RunStatus::Succeeded, "{run:?}");
    // 不成立分支（第 4 步）没走
    let numbers: Vec<_> = run.steps.iter().map(|step| step.number).collect();
    assert_eq!(numbers, vec![1, 2, 3, 5]);
    assert_eq!(run.steps[0].message.as_ref().unwrap().code, "variable_set");
    let decided = &run.steps[1];
    assert_eq!(decided.message.as_ref().unwrap().code, "condition_met");
    assert_eq!(
        decided.checks,
        vec![ConditionCheck {
            left: "5".into(),
            op: CompareOp::Gt,
            right: "3".into(),
            met: true
        }]
    );
}

#[tokio::test]
async fn loops_count_rounds_and_set_variable_accumulates_outside() {
    let (fixture, run) = run_once(vec![
        set("s0", "sum", "0"),
        repeat(
            "loop",
            "3",
            None,
            vec![set("s1", "sum", "{= {sum} + {i}}"), set("s2", "inner", "x"), say("c", "{i}")],
            vec![],
        ),
        // 循环变量和循环里新建的变量出了循环就没了，命令里原样保留
        say("after", "{sum} {i} {inner}"),
    ])
    .await;

    assert_eq!(fixture.host().commands(), vec!["say 1", "say 2", "say 3", "say 6 {i} {inner}"]);
    assert_eq!(run.status, RunStatus::Succeeded, "{run:?}");
    let looped = &run.steps[1];
    assert_eq!(looped.number, 2);
    assert_eq!(looped.message.as_ref().unwrap().code, "loop_finished");
    // 循环体的步骤记下第几轮
    let body: Vec<_> = run
        .steps
        .iter()
        .filter(|step| step.number == 5)
        .map(|step| step.rounds.clone())
        .collect();
    assert_eq!(body, vec![vec![1], vec![2], vec![3]]);
    assert_eq!(run.steps.last().unwrap().number, 6);
    assert!(run.steps.last().unwrap().rounds.is_empty());
}

#[tokio::test]
async fn exit_conditions_are_checked_before_or_after_each_round() {
    let exit = |check| LoopExit {
        check,
        condition: condition("{i}", CompareOp::Ge, "2"),
    };
    let (fixture, run) = run_once(vec![repeat(
        "loop",
        "5",
        Some(exit(ExitCheck::BeforeRound)),
        vec![say("c", "{i}")],
        vec![say("never", "没满足")],
    )])
    .await;
    assert_eq!(fixture.host().commands(), vec!["say 1"]);
    let message = run.steps[0].message.clone().unwrap();
    assert_eq!(
        (message.code.as_str(), message.params["round"].as_str()),
        ("loop_exit_before", "2")
    );
    assert!(run.steps[0].checks[0].met);

    let (fixture, run) = run_once(vec![repeat(
        "loop",
        "5",
        Some(exit(ExitCheck::AfterRound)),
        vec![say("c", "{i}")],
        vec![],
    )])
    .await;
    assert_eq!(fixture.host().commands(), vec!["say 1", "say 2"]);
    assert_eq!(run.steps[0].message.as_ref().unwrap().code, "loop_exit_after");
}

#[tokio::test]
async fn exit_unmet_branch_runs_only_when_all_rounds_pass() {
    let never = LoopExit {
        check: ExitCheck::AfterRound,
        condition: condition("{i}", CompareOp::Gt, "10"),
    };
    let (fixture, run) = run_once(vec![repeat(
        "loop",
        "2",
        Some(never),
        vec![say("c", "{i}")],
        vec![say("unmet", "跑满了")],
    )])
    .await;
    assert_eq!(fixture.host().commands(), vec!["say 1", "say 2", "say 跑满了"]);
    assert_eq!(run.steps[0].message.as_ref().unwrap().code, "loop_exit_unmet");
    // 循环体 1 步（第 2 步），跑满分支从第 3 步开始
    assert_eq!(run.steps.last().unwrap().number, 3);
}

#[tokio::test]
async fn before_round_exit_is_only_checked_before_each_round() {
    // 「每轮开始前」只在开始前判断：最后一轮里才满足的，跑满后照样走「跑满仍未满足」
    let until_ok = LoopExit {
        check: ExitCheck::BeforeRound,
        condition: condition("{ok}", CompareOp::Eq, "1"),
    };
    let (fixture, run) = run_once(vec![
        set("init", "ok", "0"),
        repeat(
            "loop",
            "3",
            Some(until_ok),
            vec![when(
                "last",
                condition("{i}", CompareOp::Eq, "3"),
                vec![set("done", "ok", "1")],
                vec![],
            )],
            vec![say("unmet", "跑满了")],
        ),
    ])
    .await;
    assert_eq!(fixture.host().commands(), vec!["say 跑满了"]);
    assert_eq!(run.steps[1].message.as_ref().unwrap().code, "loop_exit_unmet");
}

#[tokio::test]
async fn exit_unmet_branch_is_kept_but_never_runs_without_an_exit_condition() {
    // 编辑页关掉退出条件时分支里的步骤留着（灰显），执行时不会走到
    let (fixture, run) = run_once(vec![
        repeat("loop", "2", None, vec![say("c", "{i}")], vec![say("unmet", "跑满了")]),
        say("after", "完"),
    ])
    .await;
    assert_eq!(fixture.host().commands(), vec!["say 1", "say 2", "say 完"]);
    assert_eq!(run.steps[0].message.as_ref().unwrap().code, "loop_finished");
    assert_eq!(run.status, RunStatus::Succeeded);
}

#[tokio::test]
async fn break_and_continue_affect_the_innermost_loop() {
    let (fixture, run) = run_once(vec![repeat(
        "loop",
        "5",
        None,
        vec![
            when(
                "skip",
                condition("{i}", CompareOp::Eq, "2"),
                vec![AutomationAction::Continue { id: "c".into() }],
                vec![],
            ),
            when(
                "stop",
                condition("{i}", CompareOp::Eq, "4"),
                vec![AutomationAction::Break { id: "b".into() }],
                vec![],
            ),
            say("say", "{i}"),
        ],
        vec![],
    )])
    .await;
    assert_eq!(fixture.host().commands(), vec!["say 1", "say 3"]);
    let message = run.steps[0].message.clone().unwrap();
    assert_eq!((message.code.as_str(), message.params["round"].as_str()), ("loop_broken", "4"));
    assert_eq!(run.status, RunStatus::Succeeded);
}

#[tokio::test]
async fn expression_errors_fail_the_step() {
    let (fixture, run) = run_once(vec![set("s", "name", "abc"), say("c", "{= 2 * {name}}")]).await;
    assert!(fixture.host().commands().is_empty());
    assert_eq!(run.status, RunStatus::Failed);
    let error = run.error.unwrap();
    assert_eq!(error.step, Some(2));
    assert_eq!(error.message.code, "variable_not_number");
    assert_eq!(error.message.params["value"], "abc");

    let (_, run) = run_once(vec![
        set("s", "n", "300"),
        repeat("loop", "{n}", None, vec![say("c", "x")], vec![]),
    ])
    .await;
    let error = run.error.unwrap();
    assert_eq!((error.step, error.message.code.as_str()), (Some(2), "loop_times_invalid"));

    let (_, run) =
        run_once(vec![when("if", condition("{missing}", CompareOp::Eq, "x"), vec![], vec![])])
            .await;
    assert_eq!(run.error.unwrap().message.code, "variable_missing");
}

#[tokio::test]
async fn progress_shows_the_innermost_round() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let task = fixture
        .service
        .create(draft(vec![repeat("loop", "3", None, vec![wait("w", 60)], vec![])]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    for _ in 0..50 {
        let task = fixture
            .service
            .get(SERVER, &task.id)
            .await
            .unwrap()
            .unwrap();
        if let Some(running) = task.running.filter(|running| running.step == 2) {
            assert_eq!(running.total, 2);
            assert_eq!(running.round, Some(LoopRound { current: 1, total: 3 }));
            fixture.cancel_current(&task.id).await;
            fixture.settle(&task.id).await;
            let run = fixture.only_run(&task.id).await;
            assert_eq!(run.status, RunStatus::Cancelled);
            assert_eq!(run.steps[0].message.as_ref().unwrap().code, "cancelled");
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("loop never reached the wait step");
}

#[tokio::test]
async fn inspect_draft_reports_problems_and_preview() {
    let fixture = Fixture::new(false).await;
    let mut task = draft(vec![
        command("c", "list", WhenUnmet::Fail),
        listen(custom("^There are"), 5, vec![], vec![]),
        when(
            "if",
            condition("{x}", CompareOp::Eq, "1"),
            vec![command("c2", "list", WhenUnmet::Fail), {
                let mut inner = listen(custom("x"), 5, vec![], vec![]);
                if let AutomationAction::Listen { id, .. } = &mut inner {
                    *id = "l2".into();
                }
                inner
            }],
            vec![],
        ),
    ]);
    task.name = " ".into();
    let inspection = fixture.service.inspect_draft(&task);
    // 问题和保存时的检查一样：这里只有名字是空的
    let codes: Vec<_> = inspection
        .issues
        .iter()
        .map(|issue| (issue.action_id.clone(), issue.message.code.as_str()))
        .collect();
    assert_eq!(codes, vec![(None, "name_required")]);
    // 每天 4 点：下次执行在未来
    assert!(
        inspection
            .next_run_at
            .is_some_and(|at| at > chrono::Utc::now())
    );
}

/// 复制实例目录后，两台服务器有同 ID 的任务：各管各的，互不影响（R1）。
#[tokio::test]
async fn copied_instances_keep_tasks_with_the_same_id_apart() {
    const COPY: &str = "copy";
    let fixture = Fixture::new(false).await;
    let scheduled = fixture
        .service
        .create(draft(vec![command("a1", "say hi", WhenUnmet::Skip)]))
        .await
        .unwrap();
    let on_start = fixture
        .service
        .create(on_event(
            matcher(AutomationEventKind::ServerStarted),
            vec![command("e1", "say started", WhenUnmet::Skip)],
        ))
        .await
        .unwrap();

    // 复制实例目录：副本里是同样的任务文件
    let copy_dir = fixture.dir.parent().unwrap().join(COPY);
    std::fs::create_dir_all(&copy_dir).unwrap();
    InstanceService::create(fixture.service.instance.as_ref(), spec_for(COPY, copy_dir.clone()))
        .await
        .unwrap();
    let copied_tasks = task_store::tasks_dir(&copy_dir);
    std::fs::create_dir_all(&copied_tasks).unwrap();
    for file in std::fs::read_dir(task_store::tasks_dir(&fixture.dir)).unwrap() {
        let file = file.unwrap();
        std::fs::copy(file.path(), copied_tasks.join(file.file_name())).unwrap();
    }

    // 两边各读一份，定时重读之后也不会合成一个
    assert_eq!(fixture.service.list(COPY).await.unwrap().len(), 2);
    fixture.service.reload_all().await.unwrap();
    fixture.service.reload_all().await.unwrap();
    {
        let runtime = fixture.service.runtime.lock().await;
        let copy = runtime
            .tasks
            .get(&TaskKey::new(COPY, scheduled.id.clone()))
            .unwrap();
        let own = runtime.tasks.get(&key(&scheduled.id)).unwrap();
        assert_eq!(copy.dir, copy_dir);
        assert_eq!(own.dir, fixture.dir);
    }

    // 立即执行副本的任务：命令发给副本，记录写进副本的库
    fixture
        .host()
        .running
        .lock()
        .unwrap()
        .insert(COPY.into(), true);
    fixture.service.run_now(COPY, &scheduled.id).await.unwrap();
    for _ in 0..500 {
        if fixture
            .service
            .active_runs(COPY, &scheduled.id)
            .await
            .unwrap()
            .is_empty()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(*fixture.host().command_servers.lock().unwrap(), vec![COPY.to_owned()]);
    let copy_runs = fixture
        .service
        .task_runs(COPY, &scheduled.id, None, 10)
        .await
        .unwrap();
    assert_eq!(copy_runs.runs.len(), 1);
    let own_runs = fixture
        .service
        .task_runs(SERVER, &scheduled.id, None, 10)
        .await
        .unwrap();
    assert!(own_runs.runs.is_empty());

    // 副本的进程事件只触发副本的任务
    let _stop = fixture.dispatch().await;
    let _ = fixture.host().lifecycle.send(ServerLifecycleEvent {
        instance_id: COPY.into(),
        kind: ServerLifecycleKind::Started,
        run: 99,
    });
    for _ in 0..500 {
        let page = fixture
            .service
            .task_runs(COPY, &on_start.id, None, 10)
            .await
            .unwrap();
        if !page.runs.is_empty()
            && fixture
                .service
                .active_runs(COPY, &on_start.id)
                .await
                .unwrap()
                .is_empty()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let started = fixture
        .service
        .task_runs(COPY, &on_start.id, None, 10)
        .await
        .unwrap();
    assert_eq!(started.runs.len(), 1);
    let own_started = fixture
        .service
        .task_runs(SERVER, &on_start.id, None, 10)
        .await
        .unwrap();
    assert!(own_started.runs.is_empty());

    // 停用、删除副本的任务，原服的不变
    let disabled = fixture
        .service
        .set_enabled(COPY, &scheduled.id, false)
        .await
        .unwrap();
    assert!(!disabled.draft.enabled);
    let own = fixture
        .service
        .get(SERVER, &scheduled.id)
        .await
        .unwrap()
        .unwrap();
    assert!(own.draft.enabled);

    fixture
        .service
        .delete(COPY, &scheduled.id, None)
        .await
        .unwrap();
    assert!(
        fixture
            .service
            .get(COPY, &scheduled.id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        fixture
            .service
            .get(SERVER, &scheduled.id)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(task_entries(&fixture.dir).await.len(), 2);
}

/// 取消只认指定的那一次：已经换成下一次时不取消（连点、页面没刷新）。
#[tokio::test]
async fn cancel_only_stops_the_given_run() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![wait("w", 3600)]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.first_step_started(&task.id).await;
    let current = fixture
        .service
        .get(SERVER, &task.id)
        .await
        .unwrap()
        .unwrap();
    let run_id = current.running.unwrap().run_id;

    fixture
        .service
        .cancel(SERVER, &task.id, "another-run")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        fixture
            .service
            .active_runs(SERVER, &task.id)
            .await
            .unwrap()
            .len(),
        1
    );

    fixture
        .service
        .cancel(SERVER, &task.id, &run_id)
        .await
        .unwrap();
    fixture.settle(&task.id).await;
    assert_eq!(fixture.only_run(&task.id).await.status, RunStatus::Cancelled);
}

/// 改名时文件跟着改名；保存前文件被外面改过就拒绝保存，不覆盖。
#[tokio::test]
async fn task_files_follow_renames_and_refuse_stale_saves() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![command("a1", "say hi", WhenUnmet::Skip)]))
        .await
        .unwrap();
    let tasks_dir = task_store::tasks_dir(&fixture.dir);
    assert!(tasks_dir.join("每日公告.yaml").is_file());

    let mut renamed = draft(vec![command("a1", "say hi", WhenUnmet::Skip)]);
    renamed.name = "晚间公告".into();
    let task = fixture
        .service
        .update(SERVER, &task.id, renamed.clone(), Some(&task.revision))
        .await
        .unwrap();
    assert!(!tasks_dir.join("每日公告.yaml").exists());
    let path = tasks_dir.join("晚间公告.yaml");
    assert!(path.is_file());

    // 外面改了文件：旧的版本号保存被拒绝
    let text = std::fs::read_to_string(&path)
        .unwrap()
        .replace("say hi", "say changed");
    std::fs::write(&path, text).unwrap();
    let error = fixture
        .service
        .update(SERVER, &task.id, renamed.clone(), Some(&task.revision))
        .await
        .unwrap_err();
    assert_eq!(error, AutomationServiceError::FileChanged);
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains("say changed")
    );

    // 重新打开（拿到新版本号）就能保存
    let fresh = fixture
        .service
        .get(SERVER, &task.id)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(fresh.revision, task.revision);
    fixture
        .service
        .update(SERVER, &task.id, renamed, Some(&fresh.revision))
        .await
        .unwrap();
}

/// 软件外面改的、写坏的、重复 id 的文件：改的生效；坏的不运行、报出来，改好后恢复。
#[tokio::test]
async fn hand_edited_task_files() {
    let fixture = Fixture::new(false).await;
    let _ = fixture.service.list(SERVER).await.unwrap();
    fixture.service.reload_all().await.unwrap();
    let tasks_dir = task_store::tasks_dir(&fixture.dir);
    std::fs::create_dir_all(&tasks_dir).unwrap();
    let good = "version: 1\nid: hello\nname: 打招呼\ntrigger:\n  schedule: '0 0 4 * * *'\nsteps:\n  - command: say hi\n";
    std::fs::write(tasks_dir.join("hello.yaml"), good).unwrap();

    // 每两秒的检查会发现新文件
    fixture.service.check_files().await;
    let listed = fixture.service.list(SERVER).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, "hello");
    assert!(
        fixture
            .service
            .file_problems(SERVER)
            .await
            .unwrap()
            .is_empty()
    );

    // 写坏：任务不运行、不在列表里，问题带文件名和行列
    std::fs::write(tasks_dir.join("hello.yaml"), good.replace("- command", "- comand")).unwrap();
    fixture.service.check_files().await;
    assert!(fixture.service.list(SERVER).await.unwrap().is_empty());
    let problems = fixture.service.file_problems(SERVER).await.unwrap();
    assert_eq!(problems.len(), 1);
    assert_eq!(problems[0].file, "hello.yaml");
    assert_eq!(problems[0].task_id.as_deref(), Some("hello"));
    assert_eq!(problems[0].message.code, "file_unknown_key");
    assert_eq!(problems[0].message.params["key"], "comand");
    assert_eq!(problems[0].line, Some(7));
    assert_eq!(
        fixture.service.run_now(SERVER, "hello").await.unwrap_err(),
        AutomationServiceError::TaskNotFound
    );

    // 改好后自动恢复
    std::fs::write(tasks_dir.join("hello.yaml"), good).unwrap();
    fixture.service.check_files().await;
    assert_eq!(fixture.service.list(SERVER).await.unwrap().len(), 1);

    // 内容检查不通过（空命令）：报出第几步
    std::fs::write(
        tasks_dir.join("hello.yaml"),
        good.replace("- command: say hi", "- wait: 1s\n  - command: ''"),
    )
    .unwrap();
    let problems = fixture.service.file_problems(SERVER).await.unwrap();
    assert_eq!(problems[0].step, Some(2));
    std::fs::write(tasks_dir.join("hello.yaml"), good).unwrap();

    // 两个文件 id 重复：两个都不运行
    std::fs::write(tasks_dir.join("copy.yaml"), good).unwrap();
    assert!(fixture.service.list(SERVER).await.unwrap().is_empty());
    let problems = fixture.service.file_problems(SERVER).await.unwrap();
    assert_eq!(problems.len(), 2);
    assert!(
        problems
            .iter()
            .all(|problem| problem.message.code == "file_duplicate_id")
    );
    std::fs::remove_file(tasks_dir.join("copy.yaml")).unwrap();
    assert_eq!(fixture.service.list(SERVER).await.unwrap().len(), 1);
}

/// 文件有误的任务打开编辑：说清楚是文件有误（不说「不存在」），卡片上的问题带出第几步在哪一行。
#[tokio::test]
async fn a_task_with_a_broken_file_cannot_be_opened_and_points_at_the_line() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![command("a1", "say hi", WhenUnmet::Skip)]))
        .await
        .unwrap();
    let path = task_store::tasks_dir(&fixture.dir).join("每日公告.yaml");
    let text = std::fs::read_to_string(&path).unwrap();
    // 第 2 步的循环次数超过上限：格式没错，内容检查不过
    let broken = text
        .replace("steps:\n", "steps:\n  - wait: 1m\n  - loop: '500'\n    do:\n      - wait: 1m\n");
    std::fs::write(&path, &broken).unwrap();

    assert_eq!(
        fixture.service.get(SERVER, &task.id).await,
        Err(AutomationServiceError::FileInvalid)
    );
    let problems = fixture.service.file_problems(SERVER).await.unwrap();
    assert_eq!(problems.len(), 1);
    assert_eq!(problems[0].step, Some(2));
    let line = broken
        .lines()
        .position(|line| line.contains("- loop:"))
        .unwrap() as u32
        + 1;
    assert_eq!(problems[0].line, Some(line));
    // 真的不存在的任务照旧是「没有」
    assert_eq!(fixture.service.get(SERVER, "no-such-task").await, Ok(None));
}

/// 任务文件没了（手删）：记录标成已删除；放回来以后去掉标记，已执行次数接着算（同一个 id
/// 就是同一个任务）。
#[tokio::test]
async fn vanished_task_files_mark_their_runs() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let task = fixture
        .service
        .create(draft(vec![command("a1", "say hi", WhenUnmet::Skip)]))
        .await
        .unwrap();
    let task_key = key(&task.id);
    fixture
        .service
        .trigger(&task_key, schedule_trigger(), TriggerMode::Auto, None)
        .await
        .unwrap();
    fixture.settle(&task.id).await;
    let path = task_store::tasks_dir(&fixture.dir).join("每日公告.yaml");
    let text = std::fs::read_to_string(&path).unwrap();

    std::fs::remove_file(&path).unwrap();
    assert!(fixture.service.list(SERVER).await.unwrap().is_empty());
    let page = fixture
        .service
        .task_runs(SERVER, &task.id, None, 10)
        .await
        .unwrap();
    assert!(page.runs[0].task_deleted);

    std::fs::write(&path, text).unwrap();
    let tasks = fixture.service.list(SERVER).await.unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].run_count, 1, "放回来的是同一个任务，次数不清零");
    let page = fixture
        .service
        .task_runs(SERVER, &task.id, None, 10)
        .await
        .unwrap();
    assert!(!page.runs[0].task_deleted);
}

/// 停用时把「检查到的时间点」清掉：之后（哪怕是软件关着时在文件里）重新启用，
/// 停用期间的时间点不算错过、不补跑。
#[tokio::test]
async fn disabling_clears_the_schedule_checkpoint() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![wait("w", 1)]))
        .await
        .unwrap();
    let database = sealantern_feature::server::open_instance_database(&fixture.dir)
        .await
        .unwrap();
    let checkpoint =
        || sealantern_feature::server::automation::store::checked_until(&database, &task.id);
    fixture.service.write_resets(None).await;
    assert!(checkpoint().await.unwrap().is_some());

    fixture
        .service
        .set_enabled(SERVER, &task.id, false)
        .await
        .unwrap();
    fixture.service.write_resets(None).await;
    assert_eq!(checkpoint().await.unwrap(), None);
}

/// 用完次数自动停用后，在文件里改回启用：和在软件里重新启用一样重新计数，触发照常执行。
#[tokio::test]
async fn re_enabling_in_the_file_restarts_the_count() {
    let fixture = Fixture::new(false).await;
    let mut once = draft(vec![wait("w", 1)]);
    once.settings.max_runs = Some(1);
    let task = fixture.service.create(once).await.unwrap();
    let task_key = key(&task.id);
    let auto = || {
        fixture
            .service
            .trigger(&task_key, schedule_trigger(), TriggerMode::Auto, None)
    };
    assert_eq!(auto().await.unwrap(), Accepted::Started);
    fixture.settle(&task.id).await;
    let path = task_store::tasks_dir(&fixture.dir).join("每日公告.yaml");
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("enabled: false"), "{text}");

    std::fs::write(&path, text.replace("enabled: false\n", "")).unwrap();
    fixture.service.reload_all().await.unwrap();
    let viewed = fixture
        .service
        .get(SERVER, &task.id)
        .await
        .unwrap()
        .unwrap();
    assert!(viewed.draft.enabled);
    assert_eq!(viewed.run_count, 0);
    assert_eq!(auto().await.unwrap(), Accepted::Started);
}

/// 执行中文件被外面删掉：这次跑完，排队的移出，不再接受触发（不然会一直排队、一直执行）。
#[tokio::test]
async fn a_running_task_whose_file_vanishes_stops_taking_triggers() {
    let fixture = Fixture::new(false).await;
    let mut queued = draft(vec![wait("w", 3600)]);
    queued.settings.when_running = WhenRunning::Queue;
    let task = fixture.service.create(queued).await.unwrap();
    let task_key = key(&task.id);
    let auto = || {
        fixture
            .service
            .trigger(&task_key, schedule_trigger(), TriggerMode::Auto, None)
    };
    assert_eq!(auto().await.unwrap(), Accepted::Started);
    fixture.first_step_started(&task.id).await;
    assert_eq!(auto().await.unwrap(), Accepted::Queued);

    let path = task_store::tasks_dir(&fixture.dir).join("每日公告.yaml");
    std::fs::remove_file(&path).unwrap();
    fixture.service.reload_all().await.unwrap();
    assert!(auto().await.is_err(), "no more triggers once the file is gone");
    let active = fixture.service.active_runs(SERVER, &task.id).await.unwrap();
    assert_eq!(active.len(), 1, "the queued run was dropped");
}

/// 总执行次数只记开始执行的；排队的占名额，移出队列后名额空出来，实际执行次数等于设定（问题 8）。
#[tokio::test]
async fn queued_runs_hold_quota_until_they_start_or_leave() {
    let fixture = Fixture::new(false).await;
    let mut limited = draft(vec![wait("w", 3600)]);
    limited.settings.max_runs = Some(3);
    limited.settings.when_running = WhenRunning::Queue;
    let task = fixture.service.create(limited).await.unwrap();
    let task_key = key(&task.id);
    let auto = || {
        fixture
            .service
            .trigger(&task_key, schedule_trigger(), TriggerMode::Auto, None)
    };

    assert_eq!(auto().await.unwrap(), Accepted::Started);
    fixture.first_step_started(&task.id).await;
    assert_eq!(auto().await.unwrap(), Accepted::Queued);
    // 排队的移出：名额空出来，任务还是启用的
    fixture
        .service
        .dequeue(SERVER, &task.id, DequeueTarget::All)
        .await
        .unwrap();
    assert_eq!(auto().await.unwrap(), Accepted::Queued);
    let viewed = fixture
        .service
        .get(SERVER, &task.id)
        .await
        .unwrap()
        .unwrap();
    assert!(viewed.draft.enabled);
    assert_eq!(viewed.run_count, 1, "排队的不计数");
    // 第三个名额：接受后自动停用，排队的照样执行
    assert_eq!(auto().await.unwrap(), Accepted::Queued);
    let viewed = fixture
        .service
        .get(SERVER, &task.id)
        .await
        .unwrap()
        .unwrap();
    assert!(!viewed.draft.enabled);
    assert_eq!(auto().await.unwrap(), Accepted::Ignored);

    // 正在执行的一个个取消，排队的随后开始；不按固定间隔取消，机器忙时也不会漏掉
    for _ in 0..500 {
        let active = fixture.service.active_runs(SERVER, &task.id).await.unwrap();
        if active.is_empty() {
            break;
        }
        if let Some(run) = active.iter().find(|run| run.status == RunStatus::Running) {
            let _ = fixture.service.cancel(SERVER, &task.id, &run.id).await;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    fixture.settle(&task.id).await;
    let page = fixture
        .service
        .task_runs(SERVER, &task.id, None, 10)
        .await
        .unwrap();
    assert_eq!(page.runs.len(), 3, "实际执行次数等于设定");
    let viewed = fixture
        .service
        .get(SERVER, &task.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(viewed.run_count, 3);
}
