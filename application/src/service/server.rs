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
    CommandBuildMode, CommandBuildRequest, Daemon, DaemonTerminationSign, JavaEnvironment,
    Terminal, TerminalStream, WindowsConsoleEncoding, build_command,
};
use sealantern_feature::app_plugin::ServerLifecycleEvent;
use sealantern_feature::java::detect_java_installations;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard, broadcast};

use crate::error::ServerError;
use crate::port::{InstanceService, ServerService, SettingsService};

use super::{CoreInstanceService, CoreSettingsService, LogRecorder};

/// 优雅停止时等待进程退出的最长时长。
const STOP_GRACEFUL_TIMEOUT: Duration = Duration::from_secs(10);
/// 状态轮询间隔。
const POLL_INTERVAL: Duration = Duration::from_millis(200);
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
}

enum ProcessObservation {
    Running(u32),
    Stopped(Option<LogRecorder>),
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
        self.service.request_stop_for_restart(&instance.id).await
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
    lifecycle_events: broadcast::Sender<ServerLifecycleEvent>,
    /// 启动中的实例集合。
    starting: Mutex<HashSet<String>>,
    /// 停止中的实例集合。
    stopping: Mutex<HashSet<String>>,
    /// 每个实例独立的生命周期操作锁。
    lifecycle_locks: Mutex<HashMap<String, Weak<AsyncMutex<()>>>>,
    /// 探测到并已按主版本降序缓存的本机 Java 安装列表；首次探测到结果（含“无可用
    /// Java”的空列表）时填充，之后复用，避免每次启动都扫描文件系统。`spawn_blocking`
    /// 任务被取消或 panic（探测任务本身失败）时不写入缓存，下次启动可重试。
    java_installations: Mutex<Option<Vec<JavaInfo>>>,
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
            lifecycle_events: broadcast::Sender::new(128),
            starting: Mutex::new(HashSet::new()),
            stopping: Mutex::new(HashSet::new()),
            lifecycle_locks: Mutex::new(HashMap::new()),
            java_installations: Mutex::new(None),
        }
    }

    /// 仅接收订阅后进程注册完成和移除的事件。进程启动不代表游戏服务已就绪。
    pub(crate) fn subscribe_lifecycle(&self) -> broadcast::Receiver<ServerLifecycleEvent> {
        self.lifecycle_events.subscribe()
    }

    // 在进程表锁内发布，确保并发的状态查询和重启不会颠倒事件顺序。
    fn publish_lifecycle(&self, id: &str, running: bool) {
        let _ = self
            .lifecycle_events
            .send(ServerLifecycleEvent { instance_id: id.to_owned(), running });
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

    /// 只有完成日志管线注册的进程才发布过启动事件，启动回滚不发送孤立的停止事件。
    fn unregister_process(
        &self,
        processes: &mut HashMap<String, ManagedProcess>,
        id: &str,
    ) -> Option<LogRecorder> {
        let recorder = processes.remove(id)?.recorder?;
        self.publish_lifecycle(id, false);
        Some(recorder)
    }

    /// 一次锁内完成进程检查、注销和通知，避免多个观察者重复报告同一次退出。
    fn observe_process(&self, id: &str) -> Result<ProcessObservation, ServerServiceError> {
        let mut processes = self.processes_lock()?;
        let Some(managed) = processes.get_mut(id) else {
            return Ok(ProcessObservation::Stopped(None));
        };
        if managed
            .daemon
            .poll()
            .map_err(|error| ServerError::OperationFailed { source: Box::new(error) })?
            .is_some()
        {
            Ok(ProcessObservation::Stopped(self.unregister_process(&mut processes, id)))
        } else {
            Ok(ProcessObservation::Running(managed.daemon.id()))
        }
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
            .map(|s| s.contains(id))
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

    fn mark_stopping(&self, id: &str) {
        if let Ok(mut s) = self.stopping.lock() {
            s.insert(id.to_string());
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
        let (state, pid, uptime_secs) = match self.observe_process(&id_str)? {
            ProcessObservation::Running(pid) => {
                let state = if self.is_stopping(&id_str) {
                    ServerState::Stopping
                } else if self.is_starting(&id_str) {
                    ServerState::Starting
                } else {
                    ServerState::Running
                };
                let uptime = started_at.and_then(|time| current_timestamp_secs().checked_sub(time));
                (state, Some(pid), uptime)
            }
            ProcessObservation::Stopped(recorder) => {
                spawn_recorder_shutdown(recorder);
                (ServerState::Stopped, None, None)
            }
        };
        Ok(ServerSnapshot {
            instance_id: id_str,
            state,
            pid,
            uptime_secs,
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
        self.start_unlocked(id, &instance).await
    }

    async fn restart(&self, id: &InstanceId) -> Result<(), ServerServiceError> {
        let lifecycle_guard = self.lock_lifecycle(id).await?;
        let instance = self.find_instance(id).await?;
        let driver = ServerRestartDriver {
            service: self,
            _lifecycle_guard: &lifecycle_guard,
        };
        restart_instance(&driver, &instance, RestartPolicy { stop_timeout: STOP_GRACEFUL_TIMEOUT })
            .await
            .map_err(|error| {
                tracing::error!(
                    target: "sealantern.application.server",
                    instance_id = id.as_str(),
                    error = %error,
                    "failed to restart server process"
                );
                ServerServiceError::OperationFailed
            })?;
        Ok(())
    }

    async fn stop(&self, id: &InstanceId) -> Result<(), ServerServiceError> {
        let _guard = self.lock_lifecycle(id).await?;
        self.find_instance(id).await?;
        self.stop_unlocked(id).await
    }

    async fn force_stop(&self, id: &InstanceId) -> Result<(), ServerServiceError> {
        let _guard = self.lock_lifecycle(id).await?;
        self.find_instance(id).await?;
        self.force_stop_unlocked(id)
    }

    async fn send_command(&self, id: &InstanceId, command: &str) -> Result<(), ServerServiceError> {
        // 先确认实例存在：进程表里没有条目只说明"当前没有运行中的进程"，
        // 并不代表实例本身不存在。缺了这步，未注册的 ID 会被误报成
        // `server_not_running`（HTTP 409），而不是 `instance_not_found`（404）。
        self.find_instance(id).await?;
        self.send_command_inner(id, command).await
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
        match self.observe_process(&id_str)? {
            ProcessObservation::Running(_) => return Err(ServerError::InvalidState.into()),
            ProcessObservation::Stopped(recorder) => spawn_recorder_shutdown(recorder),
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
        self.processes_lock()?
            .insert(id_str.clone(), ManagedProcess { daemon, terminal, recorder: None });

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
                self.clear_starting(&id_str);
                return Err(ServerError::InvalidState.into());
            };
            (
                managed.terminal.take_output(TerminalStream::Stdout),
                managed.terminal.take_output(TerminalStream::Stderr),
            )
        };
        // 控制台空行策略来自全局设置（读取失败时回落到默认丢弃）。
        let drop_empty_line = self
            .settings_service
            .get()
            .await
            .map(|settings| settings.console_drop_empty_line)
            .unwrap_or(true);
        let recorder = LogRecorder::start(
            id_str.clone(),
            &instance.directory,
            stdout,
            stderr,
            drop_empty_line,
        )
        .await;
        let mut processes = self.processes_lock()?;
        self.clear_starting(&id_str);
        let Some(managed) = processes.get_mut(&id_str) else {
            spawn_recorder_shutdown(Some(recorder));
            return Err(ServerError::InvalidState.into());
        };
        managed.recorder = Some(recorder);
        self.publish_lifecycle(&id_str, true);

        Ok(())
    }

    async fn stop_unlocked(&self, id: &InstanceId) -> Result<(), ServerServiceError> {
        let id_str = id.as_str().to_string();

        // 优雅停止：向控制台发送 stop，等待退出。
        self.send_command_inner(id, "stop").await?;
        self.mark_stopping(&id_str);

        let deadline = Instant::now() + STOP_GRACEFUL_TIMEOUT;
        loop {
            if let ProcessObservation::Stopped(recorder) = self.observe_process(&id_str)? {
                self.clear_stopping(&id_str);
                if let Some(recorder) = recorder {
                    recorder.shutdown().await;
                }
                return Ok(());
            }
            if Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }

        // 超时：强制终止进程树；失败时保留受管进程原状并返回错误。
        let recorder = self.terminate_process(&id_str)?;
        self.clear_stopping(&id_str);
        if let Some(recorder) = recorder {
            recorder.shutdown().await;
        }
        Ok(())
    }

    fn terminate_process(&self, id: &str) -> Result<Option<LogRecorder>, ServerServiceError> {
        let mut processes = self.processes_lock()?;
        if let Some(managed) = processes.get_mut(id)
            && let Err(error) = managed.daemon.terminate_tree()
        {
            // 终止前已退出时，守护进程会报告异常，但此时可以确定表项已失效。
            if error.sign() == DaemonTerminationSign::ProcessAlreadyExited {
                spawn_recorder_shutdown(self.unregister_process(&mut processes, id));
                self.clear_lifecycle_flags(id);
            }
            return Err(ServerError::OperationFailed { source: Box::new(error) }.into());
        }
        Ok(self.unregister_process(&mut processes, id))
    }

    fn force_stop_unlocked(&self, id: &InstanceId) -> Result<(), ServerServiceError> {
        spawn_recorder_shutdown(self.terminate_process(id.as_str())?);
        self.clear_lifecycle_flags(id.as_str());
        Ok(())
    }

    /// 为重启流程请求优雅停止，不等待退出或执行超时强杀。
    async fn request_stop_for_restart(&self, id: &InstanceId) -> Result<(), ServerServiceError> {
        self.send_command_inner(id, "stop").await?;
        self.mark_stopping(id.as_str());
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
            Ok(Some(_)) => {
                spawn_recorder_shutdown(self.unregister_process(&mut processes, &id_str));
                return Err(ServerError::NotRunning.into());
            }
            Err(error) => {
                return Err(ServerError::OperationFailed { source: Box::new(error) }.into());
            }
        }

        // 写入 stdin 是短同步 IO（单行命令），直接持有锁执行。
        managed
            .terminal
            .write_line(command)
            .map_err(|e| ServerError::OperationFailed { source: Box::new(e) })?;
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

    use super::{CoreInstanceService, CoreServerService, CoreSettingsService};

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

    #[cfg(unix)]
    #[tokio::test]
    async fn lifecycle_reports_registered_process_and_observed_exit_only_once() {
        use crate::port::{InstanceService, ServerService};
        use sealantern_contract::server::ServerState;
        use sealantern_core::instance::StartupMode;

        let root = tempfile::tempdir().unwrap();
        let (instances, settings) = test_services(root.path()).await;
        let directory = root.path().join("instances").join("demo");
        std::fs::create_dir_all(&directory).unwrap();
        let mut spec = sample_spec("demo", directory);
        spec.launch.startup_mode = StartupMode::Custom;
        spec.launch.startup_target = None;
        spec.launch.custom_executable = Some(PathBuf::from("/bin/sh"));
        spec.launch.custom_arguments = vec!["-c".into(), "read line".into()];
        let instance = instances.create(spec).await.unwrap();
        let service = CoreServerService::new(instances, settings);
        *service.java_installations.lock().unwrap() = Some(vec![]);
        let mut events = service.subscribe_lifecycle();
        service.start(&instance.id).await.unwrap();
        let started = events.try_recv().unwrap();
        assert_eq!(started.instance_id, "demo");
        assert!(started.running);
        assert!(service.start(&instance.id).await.is_err());

        // 用一行输入结束测试子进程，两个查询只能有一个移除表项。
        service.send_command(&instance.id, "exit").await.unwrap();
        service
            .processes_lock()
            .unwrap()
            .get_mut("demo")
            .unwrap()
            .daemon
            .wait()
            .unwrap();
        let (first, second) =
            tokio::join!(service.status(&instance.id), service.status(&instance.id));
        assert_eq!(first.unwrap().state, ServerState::Stopped);
        assert_eq!(second.unwrap().state, ServerState::Stopped);
        let stopped = events.try_recv().unwrap();
        assert_eq!(stopped.instance_id, "demo");
        assert!(!stopped.running);
        assert!(events.is_empty());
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
}
