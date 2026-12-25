//! 服务器进程管理服务实现。
//!
//! 实现 [`crate::port::ServerService`] 能力端口，管理实例对应的
//! 服务器进程生命周期（启动/停止/强制停止/状态/控制台命令）。
//!
//! 进程管理基于 `core` 的 `process` 原语（[`Daemon`]、[`Terminal`]、
//! [`build_command`]）；启动配置来自实例记录（[`CoreInstanceService`]）。
//!
//! 错误分层：内部以应用层主错误 [`ServerError`] 为源头，暴露
//! [`ServerService`] 时统一转为接口契约错误 [`ServerServiceError`]。

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use sealantern_contract::ServerServiceError;
use sealantern_contract::java::JavaInfo;
use sealantern_contract::server::{ServerSnapshot, ServerState};
use sealantern_core::instance::{
    Instance, InstanceId, InstanceLifecycleState, InstanceRestartDriver, RestartPolicy,
    StartupMode, restart_instance,
};
use sealantern_core::process::{
    CommandBuildMode, CommandBuildRequest, Daemon, JavaEnvironment, Terminal, TerminalStream,
    WindowsConsoleEncoding, build_command,
};
use sealantern_core::provisioning::CoreKind;
use sealantern_feature::java::detect_java_installations;
use sealantern_feature::server::log::{LogSource, generic_body};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard, broadcast};

use crate::error::ServerError;
use crate::port::{InstanceService, ServerService, SettingsService};

use super::{
    CoreInstanceService, CoreSettingsService, LogRecorder, append_detached_app_log,
    subscribe_log_events,
};

/// 优雅停止时等待进程退出的最长时长。
const STOP_GRACEFUL_TIMEOUT: Duration = Duration::from_secs(10);
/// 状态轮询间隔。
const POLL_INTERVAL: Duration = Duration::from_millis(200);
/// 后台检查进程是否已经退出的间隔。
const EXIT_WATCH_INTERVAL: Duration = Duration::from_secs(1);
/// 管理员在游戏里执行 `/stop` 时服务端打出的那一行（异常退出时只有 `Stopping server`）。
const STOP_COMMAND_BODY: &str = "Stopping the server";
/// 控制台里发出 `stop` 后，等服务器确认（打出 [`STOP_COMMAND_BODY`] 或退出）的时间；
/// 超过还没确认就当这次 stop 没生效（比如被插件拦下），恢复成运行中。
const STOP_CONFIRM_TIMEOUT: Duration = Duration::from_secs(30);
/// EULA 文件名（实例目录内）。
const EULA_FILE_NAME: &str = "eula.txt";
/// 自动同意 EULA 时写入的内容；与历史版本一致，无条件覆盖以修复 JVM
/// 自行落出的 `eula=false` 文件。
const EULA_ACCEPTED_CONTENT: &str = "# Auto-accepted by Sea Lantern\neula=true\n";

/// 一个受管服务器进程：守护进程 + 已转移的标准流终端 + 日志记录管线。
struct ManagedProcess {
    daemon: Daemon,
    terminal: Terminal,
    recorder: Option<LogRecorder>,
    /// 这次启动的编号（见 [`ServerLifecycleEvent::run`]）。
    run: u64,
}

/// 下一次启动的编号：整个软件里每启动一次服务器进程加一，从 1 开始。
static NEXT_RUN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// 服务器进程状态变化。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerLifecycleKind {
    /// 进程已拉起。
    Started,
    /// 软件或管理员要求的停止（停止按钮、重启、`stop` 命令、游戏内 `/stop`）。
    Stopped,
    /// 没有人要求停止，进程自己退出了。
    Crashed { exit_code: Option<i32> },
}

/// 某个服务器的进程状态变化。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerLifecycleEvent {
    pub instance_id: String,
    pub kind: ServerLifecycleKind,
    /// 是哪一次启动的进程（每启动一次服务器进程编号加一，日志里的 [`LogEvent::run`] 也是它）：
    /// 进程状态和日志走两条广播，先后不一定，重启时旧进程最后的输出也可能晚到，
    /// 要靠它分清一行日志是不是这次启动的。
    pub run: u64,
}

/// 是不是让这个核心停止的控制台命令（见 [`CoreKind::stop_commands`]）：按核心认，
/// 游戏服上输入 `end` 只会回一句「未知命令」，不能当成要停。
fn is_stop_command(core: CoreKind, command: &str) -> bool {
    let command = command.trim();
    let command = command.strip_prefix('/').unwrap_or(command);
    let (name, rest) = command
        .split_once(char::is_whitespace)
        .unwrap_or((command, ""));
    core.stop_commands().iter().any(|stop| {
        name.eq_ignore_ascii_case(stop.name) && (rest.trim().is_empty() || stop.rest_allowed)
    })
}

/// 软件自己停服务器时发的命令（见 [`CoreKind::stop_command`]）。
fn stop_command(instance: &Instance) -> &'static str {
    CoreKind::from_filename(&instance.core_type).stop_command()
}

struct ServerRestartDriver<'a> {
    service: &'a CoreServerService,
    _lifecycle_guard: &'a OwnedMutexGuard<()>,
}

#[async_trait]
impl InstanceRestartDriver for ServerRestartDriver<'_> {
    type Error = ServerServiceError;

    async fn state(&self, instance: &Instance) -> Result<InstanceLifecycleState, Self::Error> {
        let snapshot = self.service.status_for_instance(instance)?;
        let state = match snapshot.state {
            ServerState::Starting => InstanceLifecycleState::Starting,
            ServerState::Running => InstanceLifecycleState::Running,
            ServerState::Stopping => InstanceLifecycleState::Stopping,
            ServerState::Stopped => InstanceLifecycleState::Stopped,
        };
        if !state.is_active() {
            self.service.clear_lifecycle_flags(instance.id.as_str());
        }
        Ok(state)
    }

    async fn request_stop(&self, instance: &Instance) -> Result<(), Self::Error> {
        self.service.request_stop_for_restart(instance).await
    }

    async fn await_terminal(
        &self,
        instance: &Instance,
        timeout: Duration,
    ) -> Result<InstanceLifecycleState, Self::Error> {
        let deadline = Instant::now() + timeout;
        loop {
            let state = self.state(instance).await?;
            if !state.is_active() || Instant::now() >= deadline {
                return Ok(state);
            }
            tokio::time::sleep(
                POLL_INTERVAL.min(deadline.saturating_duration_since(Instant::now())),
            )
            .await;
        }
    }

    async fn start(&self, instance: &Instance) -> Result<(), Self::Error> {
        self.service.start_unlocked(&instance.id, instance).await
    }
}

/// 基于 `core` 进程原语的服务器进程管理服务实现。
pub struct CoreServerService {
    /// 实例记录服务（读取启动配置与更新状态）。
    instance_service: Arc<CoreInstanceService>,
    /// 设置信息服务（读取控制台等全局配置）。
    settings_service: Arc<CoreSettingsService>,
    /// 进程注册表：实例 ID → 受管进程。
    processes: Mutex<HashMap<String, ManagedProcess>>,
    /// 启动中的实例集合。
    starting: Mutex<HashSet<String>>,
    /// 停止中的实例：有人要求了停止（软件的停止、重启，控制台或游戏内的 stop），状态显示为停止中，
    /// 退出时据此区分正常停止和异常退出。值是等服务器确认的截止时间：控制台发出的 `stop`
    /// 先记截止时间，服务器打出停止日志或软件自己发起的停止记为已确认（`None`），见
    /// [`STOP_CONFIRM_TIMEOUT`]。
    stopping: Mutex<HashMap<String, Option<Instant>>>,
    /// 每个实例独立的生命周期操作锁。
    lifecycle_locks: Mutex<HashMap<String, Weak<AsyncMutex<()>>>>,
    /// 探测到并已按主版本降序缓存的本机 Java 安装列表；首次探测到结果（含“无可用
    /// Java”的空列表）时填充，之后复用，避免每次启动都扫描文件系统。`spawn_blocking`
    /// 任务被取消或 panic（探测任务本身失败）时不写入缓存，下次启动可重试。
    java_installations: Mutex<Option<Vec<JavaInfo>>>,
    /// 进程状态变化广播。
    lifecycle: broadcast::Sender<ServerLifecycleEvent>,
    /// 后台退出检查是否已启动。
    exit_watcher: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl CoreServerService {
    /// 构造服务器进程管理服务。
    pub fn new(
        instance_service: Arc<CoreInstanceService>,
        settings_service: Arc<CoreSettingsService>,
    ) -> Self {
        Self {
            instance_service,
            settings_service,
            processes: Mutex::new(HashMap::new()),
            starting: Mutex::new(HashSet::new()),
            stopping: Mutex::new(HashMap::new()),
            lifecycle_locks: Mutex::new(HashMap::new()),
            java_installations: Mutex::new(None),
            lifecycle: broadcast::channel(64).0,
            exit_watcher: Mutex::new(None),
        }
    }

    /// 订阅进程状态变化（启动、停止、异常退出）。
    pub fn subscribe_lifecycle(&self) -> broadcast::Receiver<ServerLifecycleEvent> {
        self.lifecycle.subscribe()
    }

    /// 这台服务器现在的进程是第几次启动的（[`ServerLifecycleEvent::run`]）；没有进程时为空。
    /// 进程一拉起就有，早于它的第一行输出。
    pub fn current_run(&self, id: &str) -> Option<u64> {
        self.processes_lock()
            .ok()?
            .get(id)
            .map(|managed| managed.run)
    }

    /// 进程从进程表移除后调用一次：有人要求过停止记为停止，否则记为异常退出。停止中的标记随之清掉。
    fn note_exit(&self, id: &str, run: u64, status: Option<ExitStatus>) {
        let requested = self
            .stopping
            .lock()
            .map(|mut stopping| stopping.remove(id).is_some())
            .unwrap_or(false);
        let kind = if requested {
            ServerLifecycleKind::Stopped
        } else {
            ServerLifecycleKind::Crashed {
                exit_code: status.and_then(|status| status.code()),
            }
        };
        tracing::info!(
            target: "sealantern.application.server",
            instance_id = id,
            kind = ?kind,
            "server process exited"
        );
        let _ = self
            .lifecycle
            .send(ServerLifecycleEvent { instance_id: id.to_owned(), kind, run });
    }

    /// 停止后台退出检查（服务容器关闭时调用）。没启动过时什么也不做。
    pub fn stop_exit_watcher(&self) {
        if let Some(task) = self
            .exit_watcher
            .lock()
            .ok()
            .and_then(|mut watcher| watcher.take())
        {
            task.abort();
        }
    }

    /// 启动后台退出检查：没有人查状态时也能及时发现进程退出。已经启动过时不重复启动。
    pub fn start_exit_watcher(self: &Arc<Self>) {
        let Ok(mut watcher) = self.exit_watcher.lock() else {
            return;
        };
        if watcher.as_ref().is_some_and(|task| !task.is_finished()) {
            return;
        }
        let service = Arc::downgrade(self);
        let mut logs = subscribe_log_events();
        *watcher = Some(tokio::spawn(async move {
            let mut interval = tokio::time::interval(EXIT_WATCH_INTERVAL);
            loop {
                tokio::select! {
                    _ = interval.tick() => {
                        let Some(service) = service.upgrade() else { break };
                        service.reap_exited();
                    }
                    event = logs.recv() => match event {
                        Ok(event) if event.line.source == "server"
                            && generic_body(&event.line.line) == STOP_COMMAND_BODY =>
                        {
                            let Some(service) = service.upgrade() else { break };
                            service.mark_stopping(&event.instance_id);
                        }
                        Ok(_) => {}
                        // 处理不过来丢了几行：可能漏掉「Stopping the server」，游戏内 /stop
                        // 会被当成异常退出。记下来，便于排查
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            tracing::warn!(skipped, "server exit watcher missed log lines");
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    },
                }
            }
        }));
    }

    /// 在这台服务器的控制台里写一行软件的日志（用户命令、软件提示、自动任务的每一步）。
    /// 服务器没在运行时直接写进日志库。软件提示和自动任务的时间、`[Sea Lantern]` 由日志管线加。
    pub async fn append_console_note(&self, id: &InstanceId, source: LogSource, line: String) {
        let line = {
            let Ok(processes) = self.processes_lock() else {
                return;
            };
            match processes
                .get(id.as_str())
                .and_then(|managed| managed.recorder.as_ref())
            {
                Some(recorder) => {
                    recorder.append_app_log(source, line);
                    return;
                }
                None => line,
            }
        };
        if let Ok(instance) = self.find_instance(id).await {
            append_detached_app_log(id.as_str(), &instance.directory, source, line).await;
        }
    }

    /// 按软件语言在控制台里写一行软件自己的提示。
    pub(crate) async fn append_app_note(
        &self,
        id: &InstanceId,
        key: &str,
        params: &[(&str, &str)],
    ) {
        let text = sealantern_i18n::t(&self.language().await, key, params);
        self.append_console_note(id, LogSource::SeaLantern, text)
            .await;
    }

    /// 操作失败时在控制台里写明原因，原样返回结果。`key` 是带 `%{reason}` 的文字。
    async fn note_failure(
        &self,
        id: &InstanceId,
        key: &str,
        result: Result<(), ServerServiceError>,
    ) -> Result<(), ServerServiceError> {
        if let Err(error) = result
            && let Some(reason) = failure_reason_key(error)
        {
            let language = self.language().await;
            let reason = sealantern_i18n::t(&language, reason, &[]);
            let text = sealantern_i18n::t(&language, key, &[("reason", &reason)]);
            self.append_console_note(id, LogSource::SeaLantern, format!("[ERROR] {text}"))
                .await;
        }
        result
    }

    /// 软件语言；设置读取失败时用默认语言。
    async fn language(&self) -> String {
        self.settings_service
            .get()
            .await
            .map(|settings| settings.language)
            .unwrap_or_default()
    }

    /// 移除所有已经退出的进程。
    fn reap_exited(&self) {
        let ids: Vec<String> = match self.processes_lock() {
            Ok(processes) => processes.keys().cloned().collect(),
            Err(_) => return,
        };
        for id in ids {
            if let Ok(recorder) = self.take_recorder_after_exit(&id) {
                spawn_recorder_shutdown(recorder);
            }
        }
        // 先收掉已经退出的，再清没生效的 stop，免得刚好退出的被当成异常退出
        self.expire_unconfirmed_stops();
    }

    async fn lock_lifecycle(&self, id: &InstanceId) -> Result<OwnedMutexGuard<()>, ServerError> {
        let lock = {
            let mut locks = self
                .lifecycle_locks
                .lock()
                .map_err(|_| ServerError::Internal {
                    source: Box::new(std::io::Error::other("lifecycle locks poisoned")),
                })?;
            // 失效弱引用只在对应实例再次访问时覆盖，避免每次获取都扫描整张表。
            if let Some(lock) = locks.get(id.as_str()).and_then(Weak::upgrade) {
                lock
            } else {
                let lock = Arc::new(AsyncMutex::new(()));
                locks.insert(id.as_str().to_owned(), Arc::downgrade(&lock));
                lock
            }
        };
        Ok(lock.lock_owned().await)
    }

    /// 按实例 ID 查找实例记录。
    async fn find_instance(&self, id: &InstanceId) -> Result<Instance, ServerError> {
        self.instance_service
            .find(id)
            .await
            .map_err(|e| ServerError::OperationFailed {
                source: Box::new(std::io::Error::other(format!("instance lookup failed: {e}"))),
            })?
            .ok_or(ServerError::InstanceNotFound)
    }

    /// 从进程表中移除指定实例的受管进程并取出日志管线（不检查状态）。
    ///
    /// 供强制终止等"无论进程状态都移除"的路径使用；锁只取一次。
    fn take_recorder_unconditional(
        &self,
        id: &str,
    ) -> Result<Option<LogRecorder>, ServerServiceError> {
        let mut processes = self.processes_lock()?;
        let Some(mut managed) = processes.remove(id) else {
            return Ok(None);
        };
        drop(processes);
        self.note_exit(id, managed.run, None);
        Ok(managed.recorder.take())
    }

    /// 若实例进程已退出，移除受管进程并取出日志管线；否则返回 `None`。
    ///
    /// 供轮询确认退出后的清理路径使用；进程仍在运行时不移除，锁只取一次。
    fn take_recorder_after_exit(
        &self,
        id: &str,
    ) -> Result<Option<LogRecorder>, ServerServiceError> {
        let mut processes = self.processes_lock()?;
        let Some(managed) = processes.get_mut(id) else {
            return Ok(None);
        };
        // 轮询失败也按已退出处理，退出码未知
        let status = match managed.daemon.poll() {
            Ok(None) => return Ok(None),
            Ok(Some(status)) => Some(status),
            Err(_) => None,
        };
        let mut managed = processes.remove(id).expect("process entry checked above");
        drop(processes);
        self.note_exit(id, managed.run, status);
        Ok(managed.recorder.take())
    }

    /// 解析实例实际使用的 Java 可执行文件，缺失时探测本机 Java 并缓存结果。
    ///
    /// 优先使用实例已配置的可执行文件；为 `None` 时回退到本机探测到的最高版本
    /// Java（`detect_java_installations` 结果已按主版本降序排列）。探测结果在
    /// 进程内缓存，避免每次启动都扫描文件系统；探测失败（任务被取消 / 无可用
    /// Java）不写入缓存，下次启动可重试。
    async fn resolve_java_executable(&self, configured: &Option<PathBuf>) -> Option<PathBuf> {
        if let Some(configured) = configured {
            return Some(configured.clone());
        }
        // 命中缓存直接返回，跳过文件系统扫描。
        if let Ok(cache) = self.java_installations.lock()
            && let Some(installations) = cache.as_ref()
        {
            return installations.first().map(|info| PathBuf::from(&info.path));
        }
        // 缓存未命中：探测本机 Java 安装（阻塞扫描，调度到阻塞线程池）。
        let detected = match tokio::task::spawn_blocking(detect_java_installations).await {
            Ok(installations) => installations,
            Err(error) => {
                tracing::warn!("java detection task failed: {error}");
                return None;
            }
        };
        // 探测成功（含空列表）即写入缓存，跳过下一次启动的文件系统扫描；
        // 任务被取消 / panic 的分支已在上方提前返回，不会写入缓存，下次可重试。
        if let Ok(mut cache) = self.java_installations.lock() {
            *cache = Some(detected.clone());
        }
        detected.first().map(|info| PathBuf::from(&info.path))
    }

    /// 由实例启动配置构建进程命令。
    ///
    /// 若实例未显式配置 Java 可执行文件（如导入已有服务器时未指定），则探测
    /// 本机已安装的 Java 并取版本最高者作为回退，避免「a Java executable is
    /// required」启动失败。探测为阻塞的文件系统扫描，经 `spawn_blocking`
    /// 调度到阻塞线程池，避免阻塞异步运行时核心线程。
    async fn build_process_command(
        &self,
        instance: &Instance,
    ) -> Result<std::process::Command, ServerError> {
        let launch = &instance.launch;
        let mode = match launch.startup_mode {
            StartupMode::Jar | StartupMode::Starter => CommandBuildMode::DirectJar,
            StartupMode::Batch => CommandBuildMode::Batch,
            StartupMode::Shell => CommandBuildMode::Shell,
            StartupMode::PowerShell => CommandBuildMode::PowerShell,
            StartupMode::Custom => CommandBuildMode::Custom,
        };

        // 组装 JVM 参数（Xmx/Xms/编码 + 实例自定义参数）。
        // 默认 JVM 参数（全局配置）当前为空，待配置功能恢复后接入。
        let jvm_arguments = build_jvm_arguments(instance, "");
        let custom_arguments = launch
            .custom_arguments
            .iter()
            .map(OsString::from)
            .collect::<Vec<_>>();

        // 解析实际使用的 Java 可执行文件：优先使用实例已配置的，缺失时回退到
        // 本机探测到的最高版本 Java（探测结果已按主版本降序排列，经缓存复用）。
        let effective_java = self.resolve_java_executable(&launch.java_executable).await;

        // 从 Java 可执行文件推导 JAVA_HOME / bin（供脚本与自定义模式注入环境）。
        let java_environment = effective_java
            .as_deref()
            .map(JavaEnvironment::from_java_executable)
            .transpose()
            .map_err(|e| ServerError::OperationFailed { source: Box::new(e) })?;

        let request = CommandBuildRequest {
            mode,
            working_directory: Path::new(&instance.directory),
            java_executable: effective_java.as_deref(),
            java_environment: java_environment.as_ref(),
            jvm_arguments: &jvm_arguments,
            entry_path: launch.startup_target.as_deref(),
            custom_command: launch.custom_command.as_deref(),
            custom_executable: launch.custom_executable.as_deref(),
            custom_arguments: &custom_arguments,
            installer_url: None,
            windows_console_encoding: WindowsConsoleEncoding::Utf8,
        };

        build_command(&request).map_err(|e| ServerError::OperationFailed { source: Box::new(e) })
    }

    fn processes_lock(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, HashMap<String, ManagedProcess>>, ServerError> {
        self.processes.lock().map_err(|_| ServerError::Internal {
            source: Box::new(std::io::Error::other("processes lock poisoned")),
        })
    }

    fn is_starting(&self, id: &str) -> bool {
        self.starting
            .lock()
            .map(|s| s.contains(id))
            .unwrap_or(false)
    }

    fn is_stopping(&self, id: &str) -> bool {
        self.stopping
            .lock()
            .map(|s| s.contains_key(id))
            .unwrap_or(false)
    }

    fn mark_starting(&self, id: &str) {
        if let Ok(mut s) = self.starting.lock() {
            s.insert(id.to_string());
        }
    }

    fn clear_starting(&self, id: &str) {
        if let Ok(mut s) = self.starting.lock() {
            s.remove(id);
        }
    }

    /// 记为停止中，已确认：软件自己发起的停止，或服务器已经打出停止日志。
    fn mark_stopping(&self, id: &str) {
        if let Ok(mut s) = self.stopping.lock() {
            s.insert(id.to_string(), None);
        }
    }

    /// 控制台发出了 `stop`：记为停止中，等服务器确认。已经是停止中时不变。
    fn mark_stop_command(&self, id: &str) {
        if let Ok(mut s) = self.stopping.lock() {
            s.entry(id.to_string())
                .or_insert_with(|| Some(Instant::now() + STOP_CONFIRM_TIMEOUT));
        }
    }

    /// 发出 `stop` 后超时还没确认也没退出的，当作 stop 没生效，恢复成运行中。
    fn expire_unconfirmed_stops(&self) {
        let now = Instant::now();
        if let Ok(mut s) = self.stopping.lock() {
            s.retain(|_, deadline| deadline.is_none_or(|deadline| deadline > now));
        }
    }

    fn clear_stopping(&self, id: &str) {
        if let Ok(mut s) = self.stopping.lock() {
            s.remove(id);
        }
    }

    fn clear_lifecycle_flags(&self, id: &str) {
        self.clear_starting(id);
        self.clear_stopping(id);
    }

    fn status_for_instance(
        &self,
        instance: &Instance,
    ) -> Result<ServerSnapshot, ServerServiceError> {
        let id_str = instance.id.as_str().to_owned();
        let started_at = instance.last_started_at_unix_secs;
        if let Some(recorder) = self.take_recorder_after_exit(&id_str)? {
            spawn_recorder_shutdown(Some(recorder));
            return Ok(ServerSnapshot {
                instance_id: id_str,
                state: ServerState::Stopped,
                pid: None,
                uptime_secs: None,
                error_message: None,
            });
        }
        let mut processes = self.processes_lock()?;
        if let Some(managed) = processes.get_mut(&id_str) {
            let state = if self.is_stopping(&id_str) {
                ServerState::Stopping
            } else if self.is_starting(&id_str) {
                ServerState::Starting
            } else {
                ServerState::Running
            };
            return Ok(ServerSnapshot {
                instance_id: id_str,
                state,
                pid: Some(managed.daemon.id()),
                uptime_secs: started_at.and_then(|time| current_timestamp_secs().checked_sub(time)),
                error_message: None,
            });
        }
        Ok(ServerSnapshot {
            instance_id: id_str,
            state: ServerState::Stopped,
            pid: None,
            uptime_secs: None,
            error_message: None,
        })
    }

    /// 同步查询实例对应服务器是否已停止。
    ///
    /// 直接查进程表（`status_for_instance`），不涉及异步 IO，供备份等
    /// 需要在阻塞上下文（如 `spawn_blocking` 回调）中复核状态的场景使用。
    /// 实例不存在时按"未运行"处理（返回 `true`），与 `status_for_instance`
    /// 的语义一致。
    pub(crate) fn server_stopped(&self, instance: &Instance) -> bool {
        matches!(
            self.status_for_instance(instance)
                .map(|snapshot| snapshot.state),
            Ok(ServerState::Stopped)
        )
    }
}

#[async_trait]
impl ServerService for CoreServerService {
    async fn status(&self, id: &InstanceId) -> Result<ServerSnapshot, ServerServiceError> {
        let instance = self.find_instance(id).await?;
        self.status_for_instance(&instance)
    }

    async fn start(&self, id: &InstanceId) -> Result<(), ServerServiceError> {
        let _guard = self.lock_lifecycle(id).await?;
        let instance = self.find_instance(id).await?;
        let result = self.start_unlocked(id, &instance).await;
        self.note_failure(id, "console.start_failed", result).await
    }

    async fn restart(&self, id: &InstanceId) -> Result<(), ServerServiceError> {
        let lifecycle_guard = self.lock_lifecycle(id).await?;
        let instance = self.find_instance(id).await?;
        let driver = ServerRestartDriver {
            service: self,
            _lifecycle_guard: &lifecycle_guard,
        };
        let policy = RestartPolicy { stop_timeout: STOP_GRACEFUL_TIMEOUT };
        let result = restart_instance(&driver, &instance, policy)
            .await
            .map_err(|error| {
                tracing::error!(
                    target: "sealantern.application.server",
                    instance_id = id.as_str(),
                    error = %error,
                    "failed to restart server process"
                );
                ServerServiceError::OperationFailed
            })
            .map(|_| ());
        self.note_failure(id, "console.restart_failed", result)
            .await
    }

    async fn stop(&self, id: &InstanceId) -> Result<(), ServerServiceError> {
        let _guard = self.lock_lifecycle(id).await?;
        let instance = self.find_instance(id).await?;
        let result = self
            .stop_unlocked(&instance, Some(STOP_GRACEFUL_TIMEOUT))
            .await;
        self.note_failure(id, "console.stop_failed", result).await
    }

    async fn force_stop(&self, id: &InstanceId) -> Result<(), ServerServiceError> {
        let _guard = self.lock_lifecycle(id).await?;
        self.find_instance(id).await?;
        let running = self.running_pid(id.as_str())?.is_some();
        let result = self.force_stop_unlocked(id);
        if running && result.is_ok() {
            self.append_app_note(id, "console.force_stopped", &[]).await;
        }
        self.note_failure(id, "console.force_stop_failed", result)
            .await
    }

    async fn send_command(&self, id: &InstanceId, command: &str) -> Result<(), ServerServiceError> {
        // 先确认实例存在：进程表里没有条目只说明"当前没有运行中的进程"，
        // 并不代表实例本身不存在。缺了这步，未注册的 ID 会被误报成
        // `server_not_running`（HTTP 409），而不是 `instance_not_found`（404）。
        let instance = self.find_instance(id).await?;
        self.send_command_inner(id, command).await?;
        // 控制台里发了停止命令：先记下「正在停止」，这次退出不算崩溃
        if is_stop_command(CoreKind::from_filename(&instance.core_type), command) {
            self.mark_stop_command(id.as_str());
        }
        Ok(())
    }

    async fn run_console_command(
        &self,
        id: &InstanceId,
        command: &str,
    ) -> Result<(), ServerServiceError> {
        let instance = self.find_instance(id).await?;
        if self.server_stopped(&instance) {
            self.append_app_note(id, "console.command_not_running", &[])
                .await;
            return Err(ServerServiceError::NotRunning);
        }
        // 先写命令再发送，服务器的回复才会排在命令后面
        for line in command.lines() {
            self.append_console_note(id, LogSource::User, line.to_owned())
                .await;
        }
        let result = self.send_command(id, command).await;
        self.note_failure(id, "console.command_failed", result)
            .await
    }
}

/// 控制台里说明失败原因的文字。实例不存在时没有控制台可写，返回空。
fn failure_reason_key(error: ServerServiceError) -> Option<&'static str> {
    match error {
        ServerServiceError::InstanceNotFound => None,
        ServerServiceError::InvalidState => Some("console.reason_invalid_state"),
        ServerServiceError::NotRunning => Some("console.reason_not_running"),
        ServerServiceError::InvalidInput => Some("console.reason_invalid_input"),
        ServerServiceError::OperationFailed => Some("console.reason_operation_failed"),
        ServerServiceError::Unsupported => Some("console.reason_unsupported"),
    }
}

impl CoreServerService {
    async fn start_unlocked(
        &self,
        id: &InstanceId,
        instance: &Instance,
    ) -> Result<(), ServerServiceError> {
        let id_str = id.as_str().to_string();

        // 清理残留进程：若旧进程仍在运行则拒绝启动，否则收敛旧日志管线。
        {
            let mut processes = self.processes_lock()?;
            if let Some(managed) = processes.get_mut(&id_str)
                && managed.daemon.poll().map(|s| s.is_none()).unwrap_or(false)
            {
                return Err(ServerError::InvalidState.into());
            }
        }
        if let Some(recorder) = self.take_recorder_after_exit(&id_str)? {
            spawn_recorder_shutdown(Some(recorder));
        }

        let mut command = match self.build_process_command(instance).await {
            Ok(command) => command,
            Err(error) => {
                tracing::error!(
                    target: "sealantern.application.server",
                    instance_id = %id_str,
                    error = %error,
                    "failed to build process command"
                );
                return Err(error.into());
            }
        };
        self.clear_stopping(&id_str);
        command.stdin(std::process::Stdio::piped());
        command.stdout(std::process::Stdio::piped());
        command.stderr(std::process::Stdio::piped());

        // 启动前文件准备：写 EULA 同意文件必须在 spawn 之前，否则 JVM 会因
        // EULA 未同意在启动瞬间自行落出 `eula=false` 并退出。
        self.write_eula_if_enabled(instance).await?;

        let mut daemon = match Daemon::spawn(&mut command) {
            Ok(daemon) => daemon,
            Err(error) => {
                tracing::error!(
                    target: "sealantern.application.server",
                    instance_id = %id_str,
                    error = %error,
                    "failed to spawn server process"
                );
                return Err(ServerError::OperationFailed { source: Box::new(error) }.into());
            }
        };
        let terminal = Terminal::from_daemon_with_input(&mut daemon, true);

        self.mark_starting(&id_str);
        let run = NEXT_RUN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.processes_lock()?
            .insert(id_str.clone(), ManagedProcess { daemon, terminal, recorder: None, run });

        // 启动元数据持久化失败时回滚进程，保证返回失败即没有运行中的新进程。
        if let Err(error) = self.instance_service.update_last_started(id).await {
            tracing::error!(
                target: "sealantern.application.server",
                instance_id = %id_str,
                error = %error,
                "failed to persist server start metadata"
            );
            if let Err(rollback_error) = self.force_stop_unlocked(id) {
                tracing::error!(
                    target: "sealantern.application.server",
                    instance_id = %id_str,
                    error = %rollback_error,
                    "failed to roll back server process after metadata persistence failure"
                );
            }
            self.clear_starting(&id_str);
            return Err(ServerError::OperationFailed {
                source: Box::new(std::io::Error::other("failed to update last started")),
            }
            .into());
        }

        // 启动日志记录管线：读取 stdout / stderr，落库并推送实时事件。
        let (stdout, stderr) = {
            let mut processes = self.processes_lock()?;
            let Some(managed) = processes.get_mut(&id_str) else {
                return Err(ServerError::InvalidState.into());
            };
            (
                managed.terminal.take_output(TerminalStream::Stdout),
                managed.terminal.take_output(TerminalStream::Stderr),
            )
        };
        // 控制台空行策略、说明行的语言来自全局设置（读取失败时回落到默认）。
        let settings = self.settings_service.get().await.ok();
        let drop_empty_line = settings
            .as_ref()
            .map(|settings| settings.console_drop_empty_line)
            .unwrap_or(true);
        let language = settings
            .map(|settings| settings.language)
            .unwrap_or_default();
        let recorder = LogRecorder::start(
            id_str.clone(),
            run,
            &instance.directory,
            stdout,
            stderr,
            drop_empty_line,
            sealantern_i18n::t(&language, "console.server_starting", &[]),
        )
        .await;
        if let Some(managed) = self.processes_lock()?.get_mut(&id_str) {
            managed.recorder = Some(recorder);
        }

        // 进程已成功拉起并注册，退出 Starting 状态（Starting 仅覆盖 spawn 竞态窗口）。
        self.clear_starting(&id_str);
        let _ = self.lifecycle.send(ServerLifecycleEvent {
            instance_id: id_str,
            kind: ServerLifecycleKind::Started,
            run,
        });

        Ok(())
    }

    /// 优雅停止，`force_after` 后还没退出就强制结束；为空时一直等到进程自己退出。
    ///
    /// 自动任务的“停止服务器”动作用它，强制等待时间由任务设置决定。
    /// 和停止按钮不同，等待退出时不占启停锁：等待可能很长（不强制结束时没有上限），
    /// 占着锁的话，服务器卡住时用户点“强制结束”“启动”都只能干等。
    /// 等待期间进程被别处结束（例如用户强制结束）就算已经停下；调用方放弃等待
    /// （执行被取消）时服务器自己继续关闭。
    pub async fn stop_with_timeout(
        &self,
        id: &InstanceId,
        force_after: Option<Duration>,
    ) -> Result<(), ServerServiceError> {
        let id_str = id.as_str().to_string();
        let pid = {
            let _guard = self.lock_lifecycle(id).await?;
            let instance = self.find_instance(id).await?;
            self.send_command_inner(id, stop_command(&instance)).await?;
            self.mark_stopping(&id_str);
            self.running_pid(&id_str)?
        };
        let Some(pid) = pid else {
            return Ok(());
        };

        let deadline = force_after.map(|timeout| Instant::now() + timeout);
        loop {
            if self.stopped_since(&id_str, pid).await? {
                return Ok(());
            }
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                break;
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }

        // 超时：重新拿锁再强制结束。拿到锁时可能已经停了，或者用户已经重新启动了一个新进程，
        // 这两种都不能再去结束
        let _guard = self.lock_lifecycle(id).await?;
        if self.stopped_since(&id_str, pid).await? {
            return Ok(());
        }
        self.terminate_after_timeout(&id_str).await
    }

    /// 正在运行的进程号；没在运行时为空。
    fn running_pid(&self, id: &str) -> Result<Option<u32>, ServerServiceError> {
        Ok(self
            .processes_lock()?
            .get(id)
            .map(|managed| managed.daemon.id()))
    }

    /// 进程号为 `pid` 的那个进程是否已经结束；结束了顺手收尾（取出日志管线、清停止中标记）。
    /// 进程表里换成了别的进程（停下后又启动了）也算结束，这时停止中标记属于新进程，不动它。
    async fn stopped_since(&self, id: &str, pid: u32) -> Result<bool, ServerServiceError> {
        match self.running_pid(id)? {
            None => {
                self.clear_stopping(id);
                return Ok(true);
            }
            Some(current) if current != pid => return Ok(true),
            Some(_) => {}
        }
        if let Some(recorder) = self.take_recorder_after_exit(id)? {
            self.clear_stopping(id);
            recorder.shutdown().await;
            return Ok(true);
        }
        Ok(false)
    }

    async fn stop_unlocked(
        &self,
        instance: &Instance,
        force_after: Option<Duration>,
    ) -> Result<(), ServerServiceError> {
        let id = &instance.id;
        let id_str = id.as_str().to_string();

        // 优雅停止：向控制台发送停止命令，等待退出。
        self.send_command_inner(id, stop_command(instance)).await?;
        self.mark_stopping(&id_str);

        let deadline = force_after.map(|timeout| Instant::now() + timeout);
        loop {
            // 单次锁内完成"判断退出 → 移除 → 取出日志管线"，避免重复取锁。
            // 进程表里已经没有了：别处（状态查询、后台检查）已经收尾
            let present = self.processes_lock()?.contains_key(&id_str);
            if !present {
                self.clear_stopping(&id_str);
                return Ok(());
            }
            if let Some(recorder) = self.take_recorder_after_exit(&id_str)? {
                self.clear_stopping(&id_str);
                recorder.shutdown().await;
                return Ok(());
            }
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                break;
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }

        self.terminate_after_timeout(&id_str).await
    }

    /// 优雅停止超时：强制终止进程树；失败时保留受管进程原状并返回错误。
    async fn terminate_after_timeout(&self, id_str: &str) -> Result<(), ServerServiceError> {
        {
            let mut processes = self.processes_lock()?;
            if let Some(managed) = processes.get_mut(id_str)
                && let Err(error) = managed.daemon.terminate_tree()
            {
                return Err(ServerError::OperationFailed { source: Box::new(error) }.into());
            }
        }
        // 终止成功后统一移除受管进程并收敛日志管线。
        let recorder = self.take_recorder_unconditional(id_str)?;
        self.clear_stopping(id_str);
        if let Some(recorder) = recorder {
            recorder.shutdown().await;
        }
        Ok(())
    }

    fn force_stop_unlocked(&self, id: &InstanceId) -> Result<(), ServerServiceError> {
        let id_str = id.as_str().to_string();

        self.mark_stopping(&id_str);
        let mut processes = self.processes_lock()?;
        if let Some(mut managed) = processes.remove(&id_str) {
            if let Err(error) = managed.daemon.terminate_tree() {
                processes.insert(id_str.clone(), managed);
                return Err(ServerError::OperationFailed { source: Box::new(error) }.into());
            }
            drop(processes);
            self.note_exit(&id_str, managed.run, None);
            let recorder = managed.recorder.take();
            spawn_recorder_shutdown(recorder);
        }
        self.clear_lifecycle_flags(&id_str);
        Ok(())
    }

    /// 为重启流程请求优雅停止，不等待退出或执行超时强杀。
    async fn request_stop_for_restart(
        &self,
        instance: &Instance,
    ) -> Result<(), ServerServiceError> {
        self.send_command_inner(&instance.id, stop_command(instance))
            .await?;
        self.mark_stopping(instance.id.as_str());
        Ok(())
    }

    /// 按全局设置把 `eula.txt` 写入实例目录；无条件覆盖以修复 JVM 自行落出的
    /// `eula=false` 文件。写入失败时启动整体失败——没有同意 EULA 的服务器必然
    /// 秒退，失败早报好过拉起一个立刻死掉的进程。
    async fn write_eula_if_enabled(&self, instance: &Instance) -> Result<(), ServerServiceError> {
        let enabled = self
            .settings_service
            .get()
            .await
            .map(|settings| settings.auto_accept_eula)
            .unwrap_or(true);
        if !enabled {
            return Ok(());
        }
        let eula_path = instance.directory.join(EULA_FILE_NAME);
        tokio::fs::write(&eula_path, EULA_ACCEPTED_CONTENT)
            .await
            .map_err(|e| ServerError::OperationFailed { source: Box::new(e) })?;
        Ok(())
    }

    /// 向服务器控制台发送命令（内部实现）。
    async fn send_command_inner(
        &self,
        id: &InstanceId,
        command: &str,
    ) -> Result<(), ServerServiceError> {
        let id_str = id.as_str().to_string();
        let mut processes = self.processes_lock()?;
        // "未运行"是高频且可预期的情况（例如用户在已停止的服务器上点控制台
        // 快捷指令），单独归类为 `NotRunning`，让宿主能给出针对性提示，而不是
        // 与"启动中重复启动"这类真正的状态冲突混在 `InvalidState` 里。
        let Some(managed) = processes.get_mut(&id_str) else {
            return Err(ServerError::NotRunning.into());
        };
        // 轮询是三态而非布尔：仍在运行才可写 stdin；已退出属于"未运行"；
        // 轮询本身失败（OS 错误）是操作失败，不能一并报成"未运行"——否则
        // 调用方会提示"服务器已停止"或返回 409，掩盖需要排查的故障。
        match managed.daemon.poll() {
            Ok(None) => {}
            Ok(Some(_)) => return Err(ServerError::NotRunning.into()),
            Err(error) => {
                return Err(ServerError::OperationFailed { source: Box::new(error) }.into());
            }
        }

        // 写入 stdin 是短同步 IO（单行命令），直接持有锁执行。
        managed
            .terminal
            .write_line(command)
            .map_err(|e| ServerError::OperationFailed { source: Box::new(e) })?;
        drop(processes);
        Ok(())
    }
}

/// 后台收敛日志记录管线（供同步清理路径使用）。
///
/// 进程退出后读取任务会随 EOF 结束，这里只负责 flush 剩余批次；
/// 后台执行以避免在同步调用链中引入异步等待。
fn spawn_recorder_shutdown(recorder: Option<LogRecorder>) {
    if let Some(recorder) = recorder {
        tokio::spawn(async move {
            recorder.shutdown().await;
        });
    }
}

/// 当前 Unix 时间戳（秒）。
fn current_timestamp_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 组装服务器进程的 JVM 参数。
///
/// 顺序（对齐历史版本 `build_managed_jvm_args`）：
/// 1. `-Xmx{max}M` / `-Xms{min}M`（来自实例内存配置）
/// 2. 编码参数（`-Dfile.encoding` 等，当前固定 UTF-8）
/// 3. 全局默认 JVM 参数（`default_jvm_args`，配置功能恢复前为空）
/// 4. 实例自定义参数（`launch.jvm_arguments`）
fn build_jvm_arguments(instance: &Instance, default_jvm_args: &str) -> Vec<OsString> {
    let mut args = vec![
        OsString::from(format!("-Xmx{}M", instance.max_memory_mib)),
        OsString::from(format!("-Xms{}M", instance.min_memory_mib)),
        OsString::from("-Dfile.encoding=UTF-8"),
        OsString::from("-Dsun.stdout.encoding=UTF-8"),
        OsString::from("-Dsun.stderr.encoding=UTF-8"),
    ];

    // 全局默认 JVM 参数（配置功能恢复后接入真实值）。
    for arg in default_jvm_args.split_whitespace() {
        args.push(OsString::from(arg));
    }

    args.extend(instance.launch.jvm_arguments.iter().map(OsString::from));
    args
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use sealantern_core::instance::InstanceId;
    use sealantern_feature::config::SettingsManager;

    use super::{
        CoreInstanceService, CoreKind, CoreServerService, CoreSettingsService, ServerLifecycleKind,
        is_stop_command,
    };

    /// 生成互不冲突的临时设置根目录。
    ///
    /// 只靠时间戳在高频调用下可能取到同一纳秒，使两个测试共用同一份带锁的
    /// 设置文件（后者会因 `AlreadyLocked` 失败）；这里追加进程内自增序号兜底。
    fn test_root() -> PathBuf {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        std::env::temp_dir()
            .join(format!("sealantern-server-lock-{}-{stamp}-{seq}", std::process::id()))
    }

    /// 以临时根目录装配共享同一设置的实例服务与设置服务。
    async fn test_services(
        root: &std::path::Path,
    ) -> (Arc<CoreInstanceService>, Arc<CoreSettingsService>) {
        let manager = SettingsManager::load(root.join("settings.json"))
            .await
            .expect("instance service");
        let settings = Arc::new(CoreSettingsService::with_manager(manager));
        (Arc::new(CoreInstanceService::new(settings.clone())), settings)
    }

    /// 构造一个最小可用的实例规格（注册表测试用）。
    fn sample_spec(id: &str, directory: PathBuf) -> sealantern_core::instance::InstanceSpec {
        use sealantern_core::instance::{InstanceSpec, LocalLaunch, StartupMode};

        let startup_target = directory.join("server.jar");
        InstanceSpec {
            id: InstanceId::new(id).expect("valid id"),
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

    #[tokio::test]
    async fn send_command_rejects_unknown_instance() {
        // 未注册的实例 ID 必须报 InstanceNotFound（HTTP 404）：进程表里没有
        // 条目只说明"当前没有运行中的进程"，不能据此推断实例不存在。
        let root = test_root();
        let (instances, settings) = test_services(&root).await;
        let service = CoreServerService::new(instances, settings);
        let id = InstanceId::new("ghost").expect("valid id");

        let error = crate::port::ServerService::send_command(&service, &id, "time set day")
            .await
            .expect_err("未知实例必须失败");
        assert_eq!(error, sealantern_contract::ServerServiceError::InstanceNotFound);
    }

    #[tokio::test]
    async fn send_command_reports_not_running_for_stopped_instance() {
        // 已注册但从未启动的实例：发命令应报 NotRunning（"服务器未运行"），
        // 与未知实例的 InstanceNotFound 区分开。
        let root = test_root();
        let (instances, settings) = test_services(&root).await;
        let directory = root.join("instances").join("stopped");
        std::fs::create_dir_all(&directory).expect("instance directory");
        crate::port::InstanceService::create(instances.as_ref(), sample_spec("stopped", directory))
            .await
            .expect("create instance");
        let service = CoreServerService::new(instances, settings);
        let id = InstanceId::new("stopped").expect("valid id");

        let error = crate::port::ServerService::send_command(&service, &id, "time set day")
            .await
            .expect_err("未运行时必须失败");
        assert_eq!(error, sealantern_contract::ServerServiceError::NotRunning);
    }

    /// 控制台日志库里的全部内容：来源和文字。
    async fn console_lines(directory: &std::path::Path) -> Vec<(String, String)> {
        let database = sealantern_feature::server::open_instance_database(directory)
            .await
            .expect("log database");
        sealantern_feature::server::log::read_logs(&database, 0, None)
            .await
            .expect("read logs")
            .into_iter()
            .map(|line| (line.source, line.line))
            .collect()
    }

    #[tokio::test]
    async fn failures_are_written_to_the_console() {
        use crate::port::ServerService;

        let root = test_root();
        let (instances, settings) = test_services(&root).await;
        let directory = root.join("instances").join("stopped");
        std::fs::create_dir_all(&directory).expect("instance directory");
        crate::port::InstanceService::create(
            instances.as_ref(),
            sample_spec("stopped", directory.clone()),
        )
        .await
        .expect("create instance");
        let language = settings_language(&settings).await;
        let service = CoreServerService::new(instances, settings);
        let id = InstanceId::new("stopped").expect("valid id");
        let text = |key: &str, params: &[(&str, &str)]| sealantern_i18n::t(&language, key, params);

        // 软件内部发的命令不写进控制台
        assert!(service.send_command(&id, "list").await.is_err());
        assert!(service.run_console_command(&id, "list").await.is_err());
        assert!(service.stop(&id).await.is_err());

        let reason = text("console.reason_not_running", &[]);
        let expected = [
            format!("[Sea Lantern] {}", text("console.command_not_running", &[])),
            format!(
                "[Sea Lantern] [ERROR] {}",
                text("console.stop_failed", &[("reason", &reason)])
            ),
        ];
        let lines = console_lines(&directory).await;
        assert_eq!(lines.len(), expected.len(), "{lines:?}");
        for ((source, line), expected) in lines.iter().zip(expected) {
            assert_eq!(source, "sealantern");
            // 前面是 `[HH:MM:SS] `
            assert_eq!(line.get(11..), Some(expected.as_str()), "{line}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    async fn settings_language(settings: &CoreSettingsService) -> String {
        crate::port::SettingsService::get(settings)
            .await
            .expect("settings")
            .language
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn console_commands_are_recorded_before_the_reply() {
        use crate::port::ServerService;

        let root = test_root();
        let (instances, settings) = test_services(&root).await;
        let directory = root.join("instances").join("echo");
        std::fs::create_dir_all(&directory).expect("instance directory");
        // cat 把收到的命令原样输出，当作服务器的回复
        let mut spec = sample_spec("echo", directory.clone());
        spec.launch.startup_mode = sealantern_core::instance::StartupMode::Custom;
        spec.launch.startup_target = None;
        spec.launch.custom_command = Some("cat".into());
        crate::port::InstanceService::create(instances.as_ref(), spec)
            .await
            .expect("create instance");
        let service = CoreServerService::new(instances, settings);
        // cat 用不到 Java：当作已经扫描过、本机没有，免得启动时去扫描系统目录，文件多的机器上会很慢
        *service.java_installations.lock().expect("java cache") = Some(Vec::new());
        let id = InstanceId::new("echo").expect("valid id");

        service.start(&id).await.expect("start");
        service
            .run_console_command(&id, "say hi")
            .await
            .expect("console command");
        service.send_command(&id, "list").await.expect("command");

        let commands = |lines: Vec<(String, String)>| {
            lines
                .into_iter()
                .filter(|(_, line)| line.contains("say hi") || line.contains("list"))
                .collect::<Vec<_>>()
        };
        let mut lines = Vec::new();
        for _ in 0..100 {
            lines = commands(console_lines(&directory).await);
            if lines.len() >= 3 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        service.force_stop(&id).await.expect("force stop");

        let line = |source: &str, text: &str| (source.to_owned(), text.to_owned());
        assert_eq!(
            lines,
            [
                line("sealantern::user", "say hi"),
                line("server", "say hi"),
                line("server", "list"),
            ]
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn lifecycle_operations_serialize_per_instance() {
        let root = test_root();
        let (instances, settings) = test_services(&root).await;
        let service = CoreServerService::new(instances, settings);
        let first = InstanceId::new("first").expect("first id");
        let second = InstanceId::new("second").expect("second id");

        let first_guard = service.lock_lifecycle(&first).await.expect("first lock");
        assert!(
            tokio::time::timeout(Duration::from_millis(20), service.lock_lifecycle(&first))
                .await
                .is_err()
        );
        let second_guard =
            tokio::time::timeout(Duration::from_millis(20), service.lock_lifecycle(&second))
                .await
                .expect("different instance must not wait")
                .expect("second lock");

        drop(first_guard);
        drop(second_guard);
        let reacquired =
            tokio::time::timeout(Duration::from_millis(20), service.lock_lifecycle(&first))
                .await
                .expect("same instance must continue after release")
                .expect("reacquired lock");

        let locks = service.lifecycle_locks.lock().expect("lifecycle locks");
        assert_eq!(locks.len(), 2);
        assert!(
            locks
                .get(second.as_str())
                .expect("second lock slot")
                .upgrade()
                .is_none()
        );
        drop(locks);
        drop(reacquired);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn eula_is_written_when_auto_accept_is_enabled() {
        // 默认 `auto_accept_eula = true`：启动前应无条件写出 `eula=true`，
        // 覆盖 JVM 可能已落出的 `eula=false`。
        let root = test_root();
        let (instances, settings) = test_services(&root).await;
        let service = CoreServerService::new(instances, settings);
        let directory = root.join("instances").join("eula-on");
        std::fs::create_dir_all(&directory).expect("instance dir should be created");
        let instance =
            sealantern_core::instance::Instance::new(sample_spec("eula-on", directory.clone()))
                .expect("valid instance");

        service
            .write_eula_if_enabled(&instance)
            .await
            .expect("eula write should succeed");

        let content = std::fs::read_to_string(directory.join("eula.txt"))
            .expect("eula.txt should be written");
        assert!(content.contains("eula=true"));
    }

    #[tokio::test]
    async fn eula_is_not_written_when_auto_accept_is_disabled() {
        let root = test_root();
        let (instances, settings) = test_services(&root).await;
        crate::port::SettingsService::update_partial(
            settings.as_ref(),
            sealantern_contract::settings::PartialAppSettings {
                auto_accept_eula: Some(false),
                ..Default::default()
            },
        )
        .await
        .expect("settings update should succeed");
        let service = CoreServerService::new(instances, settings);
        let directory = root.join("instances").join("eula-off");
        std::fs::create_dir_all(&directory).expect("instance dir should be created");
        let instance =
            sealantern_core::instance::Instance::new(sample_spec("eula-off", directory.clone()))
                .expect("valid instance");

        service
            .write_eula_if_enabled(&instance)
            .await
            .expect("disabled eula write should be a no-op");

        assert!(!directory.join("eula.txt").exists());
    }

    #[tokio::test]
    async fn exits_are_stopped_only_when_someone_asked() {
        let root = test_root();
        let (instances, settings) = test_services(&root).await;
        let service = CoreServerService::new(instances, settings);
        let mut events = service.subscribe_lifecycle();

        service.note_exit("a", 1, None);
        assert_eq!(
            events.try_recv().expect("event").kind,
            ServerLifecycleKind::Crashed { exit_code: None }
        );

        // `stop` 命令、停止按钮、游戏内 /stop 都会先记下“要求停止”
        service.mark_stop_command("a");
        service.note_exit("a", 1, None);
        assert_eq!(events.try_recv().expect("event").kind, ServerLifecycleKind::Stopped);

        // 记下的要求只对下一次退出有效
        service.note_exit("a", 1, None);
        assert!(matches!(
            events.try_recv().expect("event").kind,
            ServerLifecycleKind::Crashed { .. }
        ));
    }

    #[tokio::test]
    async fn unconfirmed_stop_commands_expire() {
        let root = test_root();
        let (instances, settings) = test_services(&root).await;
        let service = CoreServerService::new(instances, settings);

        // 控制台发出 stop：停止中，等确认
        service.mark_stop_command("a");
        assert!(service.is_stopping("a"));
        // 软件自己发起的停止已确认，之后的 stop 命令不会把它改回等确认
        service.mark_stopping("b");
        service.mark_stop_command("b");

        // 模拟超时：等确认的截止时间已过
        let past = std::time::Instant::now() - Duration::from_secs(1);
        service
            .stopping
            .lock()
            .unwrap()
            .insert("a".into(), Some(past));
        service.expire_unconfirmed_stops();
        assert!(!service.is_stopping("a"), "超时没确认的 stop 当作没生效");
        assert!(service.is_stopping("b"), "已确认的不会超时");
    }

    #[test]
    fn recognises_stop_commands_by_core() {
        let paper = CoreKind::from_filename("paper");
        assert!(is_stop_command(paper, "stop"));
        assert!(is_stop_command(paper, " /STOP "));
        assert!(!is_stop_command(paper, "stopsound @a"));
        assert!(!is_stop_command(paper, "say stop"));
        // 游戏服没有 end、shutdown：输进去只会回「未知命令」
        assert!(!is_stop_command(paper, "end"));
        assert!(!is_stop_command(paper, "shutdown"));
        // BungeeCord 一类只有 end
        let bungee = CoreKind::from_filename("bungeecord");
        assert!(is_stop_command(bungee, "end"));
        assert!(!is_stop_command(bungee, "stop"));
        assert!(is_stop_command(CoreKind::from_filename("travertine"), "end"));
        // Velocity：shutdown，别名 end、stop
        let velocity = CoreKind::from_filename("velocity");
        assert!(
            ["shutdown", "end", "stop"]
                .iter()
                .all(|c| is_stop_command(velocity, c))
        );
        // Bukkit 系认 minecraft:stop；Spigot 系（含 Paper 的分支、带 Spigot 的混合核心）
        // 还认 restart；Folia 去掉了 restart，CraftBukkit 本身没有
        for core in ["paper", "purpur", "leaf", "mohist", "arclight-neoforge", "banner"] {
            let core = CoreKind::from_filename(core);
            assert!(
                ["minecraft:stop", "restart", "spigot:restart", "/Restart"]
                    .iter()
                    .all(|c| is_stop_command(core, c)),
                "{core:?}"
            );
        }
        for core in ["folia", "craftbukkit"] {
            let core = CoreKind::from_filename(core);
            assert!(is_stop_command(core, "minecraft:stop"), "{core:?}");
            assert!(!is_stop_command(core, "restart"), "{core:?}");
        }
        // 原版、Forge、Fabric 没有命名空间写法，也没有 restart
        for core in ["vanilla", "forge", "fabric"] {
            let core = CoreKind::from_filename(core);
            assert!(is_stop_command(core, "stop"), "{core:?}");
            assert!(!is_stop_command(core, "minecraft:stop"), "{core:?}");
            assert!(!is_stop_command(core, "restart"), "{core:?}");
        }
        assert!(!is_stop_command(paper, "restartnow"));
        // 带理由：BungeeCord 的 end、Velocity 的 shutdown 及别名都能带，restart 不管后面的内容；
        // 游戏服的 stop 后面多写内容只会报参数错误
        assert!(is_stop_command(bungee, "end 维护一下"));
        assert!(is_stop_command(bungee, "/END  &c维护"));
        assert!(!is_stop_command(bungee, "endless"));
        assert!(
            ["shutdown 维护", "end 维护", "stop <red>维护"]
                .iter()
                .all(|c| is_stop_command(velocity, c))
        );
        assert!(is_stop_command(paper, "restart now"));
        assert!(is_stop_command(paper, "spigot:restart now"));
        assert!(!is_stop_command(paper, "stop now"));
        assert!(!is_stop_command(paper, "minecraft:stop now"));
        // 认不出的核心以上都算，但不是这些的照样不算
        let unknown = CoreKind::from_filename("");
        assert!(
            ["stop", "end", "shutdown", "minecraft:stop", "restart", "spigot:restart"]
                .iter()
                .all(|c| is_stop_command(unknown, c))
        );
        assert!(is_stop_command(unknown, "end 维护"));
        assert!(is_stop_command(unknown, "stop 维护"));
        assert!(!is_stop_command(unknown, "minecraft:stop 维护"));
        assert!(!is_stop_command(unknown, "endgame"));
    }

    #[test]
    fn the_app_stops_bungee_proxies_with_end() {
        let stop = |core: &str| CoreKind::from_filename(core).stop_command();
        assert_eq!(stop("BungeeCord-1.21.jar"), "end");
        assert_eq!(stop("lightfall"), "end");
        assert_eq!(stop("travertine"), "end");
        assert_eq!(stop("paper"), "stop");
        assert_eq!(stop("velocity"), "stop");
        assert_eq!(stop(""), "stop");
    }
}
