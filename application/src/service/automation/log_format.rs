//! 每台服务器的日志格式：先用核心类型的内置格式，服务器启动完成后发一条 `list` 校准。
//!
//! 校准结果只在这次运行期间有效，服务器启动或停止时清掉，重新按核心类型取：
//! 两次运行之间可能换了核心或改了日志配置，前缀会变。一次运行里只发一次。
//!
//! 「这次运行」按启动编号分（[`crate::service::ServerLifecycleEvent::run`]，日志也带着）：
//! 进程状态和日志走两条广播，启动得快时这次的启动完成可能先于「已启动」到，重启时旧进程
//! 最后的输出也可能晚到。只认现在这个进程的启动完成，「已启动」晚到也不清掉它。
//! 只有这台服务器上有用到日志事件的已启用任务时才校准，没有就不发命令。
//!
//! 用户手动填了前缀（存在 `.sealantern/automation/settings.yaml` 的 `log_prefix`）时一直按它，不再校准。

use std::sync::Arc;
use std::time::Duration;

use sealantern_contract::AutomationServiceError;
use sealantern_contract::automation::{
    AutomationAction, AutomationLogFormat, AutomationTrigger, EventMatcher, LogFormatStatus,
    LogPart, PatternTest,
};
use sealantern_core::instance::InstanceId;
use sealantern_core::provisioning::server_inspection::{ServerCategory, ServerEcosystem};
use sealantern_core::provisioning::{InspectionOptions, inspect_server_artifact};
use sealantern_feature::server::automation::event::{
    is_bungee, is_bungee_core, is_state_event, test_pattern, test_prefix,
};
use sealantern_feature::server::automation::task_store;
use sealantern_feature::server::automation::{
    DetectedFormat, LogFamily, LogFormat, family_for_core, family_for_ecosystems,
};
use tokio::sync::broadcast;

use super::{AutomationHost, CoreAutomationService, TARGET, storage_error};
use crate::port::InstanceService;

/// 等 `list` 回应的最长时间。
const CALIBRATE_TIMEOUT: Duration = Duration::from_secs(10);
/// 规则和前缀测试最多测几行、每行最多多少字符，防止一次传进来太多。
const PATTERN_TEST_MAX_LINES: usize = 500;
const PATTERN_TEST_MAX_CHARS: usize = 2000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Calibration {
    Pending,
    Running,
    Done,
}

/// 一台服务器这次运行的日志格式。
pub(super) struct ServerLog {
    /// 是哪一次启动的（服务器没在运行时为 0）。
    run: u64,
    format: Option<Arc<LogFormat>>,
    /// BungeeCord 一类代理端：开始监听端口就算启动完成（见 `event::ready_line`）。
    bungee: bool,
    /// 这次运行出现过启动完成时，那一行里的用时（没有用时为空字符串）。
    ready: Option<String>,
    calibration: Calibration,
}

/// 用到日志（不是进程状态）的匹配条件。
fn reads_logs(matcher: &EventMatcher) -> bool {
    !is_state_event(matcher.event)
}

/// 这组动作里（包括监听、判断、循环的分支）有没有监听日志的步骤。
fn actions_read_logs(actions: &[AutomationAction]) -> bool {
    actions.iter().any(|action| {
        matches!(action, AutomationAction::Listen { matcher, .. } if reads_logs(matcher))
            || action
                .branches()
                .is_some_and(|branches| branches.iter().any(|branch| actions_read_logs(branch)))
    })
}

impl<H: AutomationHost> CoreAutomationService<H> {
    /// 这台服务器当前用的日志格式；认不出时为空。
    pub(super) async fn current_log_format(&self, server_id: &str) -> Option<Arc<LogFormat>> {
        self.ready_rules(server_id).await.0
    }

    /// 认启动完成要用的：这台服务器当前的日志格式，和它是不是 BungeeCord 一类代理端。
    pub(super) async fn ready_rules(&self, server_id: &str) -> (Option<Arc<LogFormat>>, bool) {
        if let Some(entry) = self.lock_logs().get(server_id) {
            return (entry.format.clone(), entry.bungee);
        }
        let (core, bungee) = self.core_kind(server_id).await;
        // 手动填了前缀就用它，不用再校准
        let (format, calibration) = match self.manual_format(server_id).await {
            Some(format) => (Some(Arc::new(format)), Calibration::Done),
            None => (core, Calibration::Pending),
        };
        let run = self.host.current_run(server_id).unwrap_or(0);
        let mut logs = self.lock_logs();
        let entry = logs.entry(server_id.to_owned()).or_insert(ServerLog {
            run,
            format,
            bungee,
            ready: None,
            calibration,
        });
        (entry.format.clone(), entry.bungee)
    }

    /// 内置格式，按顺序认：
    /// 1. 实例里有服务端识别的结果：按体系选（有 Bukkit 的用 Bukkit 格式，混合核心也是）；
    /// 2. 没有：现场识别服务端文件，结果连同依据存进设置文件，文件没换就不再识别；
    /// 3. 识别不出来：按核心名对照；
    /// 4. 都认不出：没有内置格式，启动后发 `list` 校准（[`Self::calibrate_pending`]）。
    async fn core_format(&self, server_id: &str) -> Option<Arc<LogFormat>> {
        self.core_kind(server_id).await.0
    }

    /// [`Self::core_format`]，连同是不是 BungeeCord 一类代理端（同样按识别结果、现场识别、核心名的顺序认）。
    async fn core_kind(&self, server_id: &str) -> (Option<Arc<LogFormat>>, bool) {
        let format = |family: Option<LogFamily>| {
            family.map(|family| Arc::new(LogFormat::for_family(family)))
        };
        let Some(instance) = (match InstanceId::new(server_id) {
            Ok(id) => self.instance.find(&id).await.ok().flatten(),
            Err(_) => None,
        }) else {
            return (None, false);
        };
        if let Some(identity) = instance
            .server_metadata
            .as_ref()
            .and_then(|metadata| metadata.identity.as_ref())
            && let Some(family) = family_for_ecosystems(&identity.category, &identity.ecosystems)
        {
            return (format(family), is_bungee(&identity.ecosystems));
        }
        if let Some((family, bungee)) = self.detected_family(&instance).await {
            return (format(family), bungee);
        }
        (
            format(family_for_core(&instance.core_type)),
            is_bungee_core(&instance.core_type),
        )
    }

    /// 现场识别服务端文件得出的格式（第 2 层）。识别不出来、没有服务端文件时为空。
    async fn detected_family(
        &self,
        instance: &sealantern_core::instance::Instance,
    ) -> Option<(Option<LogFamily>, bool)> {
        let target = instance.launch.startup_target.as_ref()?;
        let path = if target.is_absolute() {
            target.clone()
        } else {
            instance.directory.join(target)
        };
        let metadata = tokio::fs::metadata(&path).await.ok()?;
        if !metadata.is_file() {
            return None;
        }
        let file = path
            .strip_prefix(&instance.directory)
            .unwrap_or(&path)
            .to_string_lossy()
            .into_owned();
        let size = metadata.len();
        let modified = metadata
            .modified()
            .ok()
            .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |at| at.as_secs() as i64);
        let settings = task_store::read_settings(&instance.directory)
            .await
            .ok()?
            .ok()?;
        if let Some(saved) = &settings.detected_format
            && saved.file == file
            && saved.size == size
            && saved.modified == modified
        {
            return Some((family_from_name(&saved.family), saved.family == BUNGEE_FAMILY));
        }
        let inspected = tokio::task::spawn_blocking(move || {
            inspect_server_artifact(&path, &InspectionOptions::default()).ok()
        })
        .await
        .ok()
        .flatten()?;
        let category = match inspected.identity.category.value {
            Some(ServerCategory::JavaGameServer) => "java_game_server",
            Some(ServerCategory::BedrockGameServer) => "bedrock_game_server",
            Some(ServerCategory::Proxy) => "proxy",
            Some(ServerCategory::Limbo) => "limbo",
            Some(ServerCategory::Unknown) | None => "unknown",
        };
        let ecosystems: Vec<String> = inspected
            .identity
            .ecosystems
            .iter()
            .map(|item| ecosystem_name(&item.value))
            .collect();
        let family = family_for_ecosystems(category, &ecosystems)?;
        let bungee = is_bungee(&ecosystems);
        let detected = DetectedFormat {
            family: match family {
                Some(family) => family_name(family),
                None if bungee => BUNGEE_FAMILY,
                None => "none",
            }
            .to_owned(),
            file,
            size,
            modified,
        };
        // 识别要一会儿：期间手动填的前缀（或外面对文件的修改）不能被开头读到的旧内容盖掉，
        // 拿着锁重新读一遍，只改识别结果。存不下也不要紧，下次再识别
        let _sync = self.sync_lock.lock().await;
        if let Ok(Ok(mut latest)) = task_store::read_settings(&instance.directory).await {
            latest.detected_format = Some(detected);
            if let Err(error) = task_store::save_settings(&instance.directory, &latest).await {
                tracing::warn!(target: TARGET, error = %error, "failed to save the detected log format");
            }
        }
        Some((family, bungee))
    }

    /// 设置文件（`.sealantern/automation/settings.yaml`）里手动填的前缀。没填、读不到，
    /// 或者正则写错（手改了文件）时为空，退回自动识别。
    async fn manual_format(&self, server_id: &str) -> Option<LogFormat> {
        let dir = self.server_dir(server_id).await.ok()?;
        let prefix = task_store::read_settings(&dir)
            .await
            .ok()?
            .ok()?
            .log_prefix?;
        match LogFormat::manual(&prefix) {
            Ok(format) => Some(format),
            Err(error) => {
                tracing::warn!(target: TARGET, server_id, %error, "invalid manual log prefix; detecting automatically");
                None
            }
        }
    }

    /// 改手动前缀：`None` 或空白改回自动识别。正则写错时拒绝（弹窗里试的时候已经提示过）。
    /// 正在运行的服务器马上换用新格式；改回自动时，已经启动完成的会在下一次检查时校准。
    pub(super) async fn set_log_prefix(
        &self,
        server_id: &str,
        prefix: Option<String>,
    ) -> Result<AutomationLogFormat, AutomationServiceError> {
        // 不去掉首尾空格：前缀末尾的空格往往是格式的一部分
        let prefix = prefix.filter(|prefix| !prefix.trim().is_empty());
        let manual = match &prefix {
            Some(prefix) => {
                Some(LogFormat::manual(prefix).map_err(|_| AutomationServiceError::InvalidInput)?)
            }
            None => None,
        };
        let dir = self.server_dir(server_id).await?;
        {
            let _sync = self.sync_lock.lock().await;
            // 设置文件写坏了（手改）时不覆盖，让用户先改好
            let mut settings = task_store::read_settings(&dir)
                .await
                .map_err(storage_error)?
                .map_err(|_| AutomationServiceError::FileChanged)?;
            settings.log_prefix = prefix.clone();
            task_store::save_settings(&dir, &settings)
                .await
                .map_err(storage_error)?;
        }

        let core = match manual {
            Some(_) => None,
            None => self.core_format(server_id).await,
        };
        if let Some(entry) = self.lock_logs().get_mut(server_id) {
            match manual {
                Some(format) => {
                    entry.format = Some(Arc::new(format));
                    entry.calibration = Calibration::Done;
                }
                None => {
                    entry.format = core;
                    entry.calibration = Calibration::Pending;
                }
            }
        }
        self.log_format_view(server_id).await
    }

    fn lock_logs(&self) -> std::sync::MutexGuard<'_, std::collections::HashMap<String, ServerLog>> {
        self.logs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 服务器启动或停止：上一次运行的校准结果和启动完成作废。晚到的旧消息不动新的
    /// （启动编号只增不减）：「已启动」晚于这次的启动完成到时不清掉它，更早那次启动的
    /// 「已启动」积压到新进程启动完成之后才处理到也不清，旧进程的停止晚于新进程启动到时也不清。
    pub(super) fn note_lifecycle(&self, server_id: &str, run: u64, started: bool) {
        let mut logs = self.lock_logs();
        if logs.get(server_id).is_some_and(|entry| {
            if started {
                entry.run < run
            } else {
                entry.run <= run
            }
        }) {
            logs.remove(server_id);
        }
    }

    /// 现在这个进程出现过启动完成时，那一行里的用时（没有用时为空字符串）；还没出现过、
    /// 没在运行时为空。
    pub(super) fn ready_state(&self, server_id: &str) -> Option<String> {
        let run = self.host.current_run(server_id)?;
        self.lock_logs()
            .get(server_id)
            .filter(|entry| entry.run == run)
            .and_then(|entry| entry.ready.clone())
    }

    /// 第 `run` 次启动的进程输出了启动完成：是现在这个进程的、这次第一次出现时记下用时，
    /// 返回真（之后的检查里会按需校准）。旧进程的、已经记过的返回假。
    pub(super) async fn note_ready(&self, server_id: &str, run: u64, seconds: String) -> bool {
        if self.host.current_run(server_id) != Some(run) {
            return false;
        }
        // 记着的是之前那次运行的（这次的「已启动」还没处理到）：先按这次重新取
        self.note_lifecycle(server_id, run, true);
        self.ready_rules(server_id).await;
        match self.lock_logs().get_mut(server_id) {
            Some(entry) if entry.run == run && entry.ready.is_none() => {
                entry.ready = Some(seconds);
                true
            }
            _ => false,
        }
    }

    /// 给已经启动完成、还没校准、又有用到日志的已启用任务的服务器校准格式。
    pub(super) async fn calibrate_pending(&self) {
        let waiting: Vec<String> = self
            .lock_logs()
            .iter()
            .filter(|(_, entry)| entry.ready.is_some() && entry.calibration == Calibration::Pending)
            .map(|(server_id, _)| server_id.clone())
            .collect();
        if waiting.is_empty() {
            return;
        }
        let needed: Vec<String> = {
            let runtime = self.runtime.lock().await;
            waiting
                .into_iter()
                .filter(|server_id| {
                    runtime.tasks.iter().any(|(key, slot)| {
                        &key.server_id == server_id
                            && slot.entry.enabled
                            && (matches!(&slot.entry.trigger, AutomationTrigger::Event(matcher) if reads_logs(matcher))
                                || actions_read_logs(&slot.entry.actions))
                    })
                })
                .collect()
        };
        for server_id in needed {
            if let Some(entry) = self.lock_logs().get_mut(&server_id) {
                entry.calibration = Calibration::Running;
            }
            let Some(service) = self.me.upgrade() else {
                return;
            };
            tokio::spawn(async move { service.calibrate(server_id).await });
        }
    }

    /// 发一条 `list`，用回应的前缀校准。没等到回应就继续用核心类型的格式。
    async fn calibrate(&self, server_id: String) {
        // 先订阅再发 `list`：广播只收订阅之后的消息，回应来得快的话会错过
        let mut logs = self.host.subscribe_logs();
        let note =
            sealantern_i18n::t(&self.host.language().await, "automation.note_calibrate", &[]);
        self.host.console_note(&server_id, note).await;
        let mut calibrated = None;
        if let Err(error) = self.host.send_command(&server_id, "list").await {
            tracing::warn!(target: TARGET, server_id, error = error.detail, "failed to send list for log format");
        } else {
            let deadline = tokio::time::Instant::now() + CALIBRATE_TIMEOUT;
            while let Ok(event) = tokio::time::timeout_at(deadline, logs.recv()).await {
                match event {
                    Ok(event)
                        if event.instance_id == server_id && event.line.source == "server" =>
                    {
                        if let Some(format) = LogFormat::calibrate(&event.line.line) {
                            calibrated = Some(format);
                            break;
                        }
                    }
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
        let mut logs = self.lock_logs();
        // 期间服务器重启过（记录被清掉或重新开始）时，结果作废
        let Some(entry) = logs
            .get_mut(&server_id)
            .filter(|entry| entry.calibration == Calibration::Running)
        else {
            return;
        };
        entry.calibration = Calibration::Done;
        match calibrated {
            Some(format) => {
                tracing::info!(target: TARGET, server_id, prefix = format.prefix_pattern(), "log format calibrated");
                entry.format = Some(Arc::new(format));
            }
            None => {
                tracing::warn!(target: TARGET, server_id, "no list response; keeping the core log format")
            }
        }
    }

    /// 编辑页用的格式状态。
    pub(super) async fn log_format_view(
        &self,
        server_id: &str,
    ) -> Result<AutomationLogFormat, AutomationServiceError> {
        self.server_dir(server_id).await?;
        let (status, prefix) = describe(self.current_log_format(server_id).await.as_deref());
        let (auto_status, auto_prefix) = if status == LogFormatStatus::Manual {
            describe(self.core_format(server_id).await.as_deref())
        } else {
            (status, prefix.clone())
        };
        Ok(AutomationLogFormat { status, prefix, auto_status, auto_prefix })
    }

    /// 试一个手动填写的前缀（日志格式弹窗里用，还没保存）。
    pub(super) fn prefix_test(&self, prefix: &str, lines: Vec<String>) -> PatternTest {
        test_prefix(prefix, &limit_lines(lines))
    }

    /// 规则测试：和执行时一样，按这台服务器当前的格式去掉前缀再匹配。
    pub(super) async fn pattern_test(
        &self,
        server_id: &str,
        part: LogPart,
        pattern: &str,
        lines: Vec<String>,
    ) -> Result<PatternTest, AutomationServiceError> {
        self.server_dir(server_id).await?;
        let format = self.current_log_format(server_id).await;
        Ok(test_pattern(part, pattern, &limit_lines(lines), format.as_deref()))
    }
}

/// 格式的状态和前缀正则；认不出时为 `Unknown`、没有正则。
fn describe(format: Option<&LogFormat>) -> (LogFormatStatus, Option<String>) {
    match format {
        Some(format) => (format.status(), Some(format.prefix_pattern().to_owned())),
        None => (LogFormatStatus::Unknown, None),
    }
}

fn limit_lines(lines: Vec<String>) -> Vec<String> {
    lines
        .into_iter()
        .take(PATTERN_TEST_MAX_LINES)
        .map(|line| line.chars().take(PATTERN_TEST_MAX_CHARS).collect())
        .collect()
}

fn family_name(family: LogFamily) -> &'static str {
    match family {
        LogFamily::Bukkit => "bukkit",
        LogFamily::Vanilla => "vanilla",
        LogFamily::Forge => "forge",
        LogFamily::Fabric => "fabric",
    }
}

/// 现场识别出 BungeeCord 一类代理端时存的格式名（没有内置格式，但启动完成另有认法）。
const BUNGEE_FAMILY: &str = "bungee";

/// 设置文件里存的格式名；`none`、`bungee` 和不认识的都是没有内置格式。
fn family_from_name(name: &str) -> Option<LogFamily> {
    match name {
        "bukkit" => Some(LogFamily::Bukkit),
        "vanilla" => Some(LogFamily::Vanilla),
        "forge" => Some(LogFamily::Forge),
        "fabric" => Some(LogFamily::Fabric),
        _ => None,
    }
}

/// 识别结果里体系的名字（和实例里存的识别结果写法一样）。
fn ecosystem_name(ecosystem: &ServerEcosystem) -> String {
    match ecosystem {
        ServerEcosystem::Vanilla => "vanilla".into(),
        ServerEcosystem::Bukkit => "bukkit".into(),
        ServerEcosystem::Paper => "paper".into(),
        ServerEcosystem::Fabric => "fabric".into(),
        ServerEcosystem::LegacyFabric => "legacy_fabric".into(),
        ServerEcosystem::Quilt => "quilt".into(),
        ServerEcosystem::Forge => "forge".into(),
        ServerEcosystem::NeoForge => "neoforge".into(),
        ServerEcosystem::Sponge => "sponge".into(),
        ServerEcosystem::Bungee => "bungee".into(),
        ServerEcosystem::Velocity => "velocity".into(),
        ServerEcosystem::Other(value) => value.clone(),
    }
}
