//! 每台服务器的日志格式：先用核心类型的内置格式，服务器启动完成后发一条 `list` 校准。
//!
//! 校准结果只在这次运行期间有效，服务器启动或停止时清掉，重新按核心类型取：
//! 两次运行之间可能换了核心或改了日志配置，前缀会变。一次运行里只发一次。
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
use sealantern_feature::server::automation::LogFormat;
use sealantern_feature::server::automation::event::{is_state_event, test_pattern, test_prefix};
use sealantern_feature::server::automation::task_store;
use tokio::sync::broadcast;

use super::{AutomationHost, CoreAutomationService, TARGET, storage_error};
use crate::port::InstanceService;

/// 等 `list` 回应的最长时间。
const CALIBRATE_TIMEOUT: Duration = Duration::from_secs(10);
/// 规则和前缀测试最多测几行、每行最多多少字符，防止一次传进来太多。
const PATTERN_TEST_MAX_LINES: usize = 500;
const PATTERN_TEST_MAX_CHARS: usize = 2000;
/// 校准前写进控制台的说明。
const CALIBRATE_NOTE: &str = "[自动任务] 检测日志格式";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Calibration {
    Pending,
    Running,
    Done,
}

/// 一台服务器这次运行的日志格式。
pub(super) struct ServerLog {
    format: Option<Arc<LogFormat>>,
    /// 这次运行已经出现过启动完成。
    ready_seen: bool,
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
        if let Some(entry) = self.lock_logs().get(server_id) {
            return entry.format.clone();
        }
        // 手动填了前缀就用它，不用再校准
        let (format, calibration) = match self.manual_format(server_id).await {
            Some(format) => (Some(Arc::new(format)), Calibration::Done),
            None => (self.core_format(server_id).await, Calibration::Pending),
        };
        self.lock_logs()
            .entry(server_id.to_owned())
            .or_insert(ServerLog { format, ready_seen: false, calibration })
            .format
            .clone()
    }

    /// 按核心类型的内置格式；代理端和不认识的核心没有。
    async fn core_format(&self, server_id: &str) -> Option<Arc<LogFormat>> {
        let id = InstanceId::new(server_id).ok()?;
        let instance = self.instance.find(&id).await.ok().flatten()?;
        LogFormat::for_core(&instance.core_type).map(Arc::new)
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

    /// 服务器启动或停止：这次运行的校准结果作废。
    pub(super) fn reset_log_format(&self, server_id: &str) {
        self.lock_logs().remove(server_id);
    }

    /// 看到了启动完成，之后的检查里会按需校准。
    pub(super) async fn note_ready(&self, server_id: &str) {
        self.current_log_format(server_id).await;
        if let Some(entry) = self.lock_logs().get_mut(server_id) {
            entry.ready_seen = true;
        }
    }

    /// 给已经启动完成、还没校准、又有用到日志的已启用任务的服务器校准格式。
    pub(super) async fn calibrate_pending(&self) {
        let waiting: Vec<String> = self
            .lock_logs()
            .iter()
            .filter(|(_, entry)| entry.ready_seen && entry.calibration == Calibration::Pending)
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
        let mut logs = self.host.subscribe_logs();
        self.host
            .console_note(&server_id, CALIBRATE_NOTE.to_owned())
            .await;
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
