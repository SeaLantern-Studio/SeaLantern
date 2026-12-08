//! 每台服务器的日志格式：先用核心类型的内置格式，服务器启动完成后发一条 `list` 校准。
//!
//! 校准结果只在这次运行期间有效，服务器启动或停止时清掉，重新按核心类型取。
//! 只有这台服务器上有用到日志事件的已启用任务时才校准，没有就不发命令。

use std::sync::Arc;
use std::time::Duration;

use sealantern_contract::AutomationServiceError;
use sealantern_contract::automation::{
    AutomationAction, AutomationLogFormat, AutomationTrigger, EventMatcher, LogFormatStatus,
    PatternTest,
};
use sealantern_core::instance::InstanceId;
use sealantern_feature::server::automation::LogFormat;
use sealantern_feature::server::automation::event::{is_state_event, test_pattern};
use tokio::sync::broadcast;

use super::{AutomationHost, CoreAutomationService, TARGET};
use crate::port::InstanceService;

/// 等 `list` 回应的最长时间。
const CALIBRATE_TIMEOUT: Duration = Duration::from_secs(10);
/// 规则测试最多测几行、每行最多多少字符，防止一次传进来太多。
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

fn actions_read_logs(actions: &[AutomationAction]) -> bool {
    actions.iter().any(|action| match action {
        AutomationAction::Listen { matcher, on_match, on_timeout, .. } => {
            reads_logs(matcher) || actions_read_logs(on_match) || actions_read_logs(on_timeout)
        }
        _ => false,
    })
}

impl<H: AutomationHost> CoreAutomationService<H> {
    /// 这台服务器当前用的日志格式；认不出时为空。
    pub(super) async fn current_log_format(&self, server_id: &str) -> Option<Arc<LogFormat>> {
        if let Some(entry) = self.lock_logs().get(server_id) {
            return entry.format.clone();
        }
        let core_type = match InstanceId::new(server_id) {
            Ok(id) => self
                .instance
                .find(&id)
                .await
                .ok()
                .flatten()
                .map(|instance| instance.core_type),
            Err(_) => None,
        };
        let format = core_type
            .as_deref()
            .and_then(LogFormat::for_core)
            .map(Arc::new);
        self.lock_logs()
            .entry(server_id.to_owned())
            .or_insert(ServerLog {
                format,
                ready_seen: false,
                calibration: Calibration::Pending,
            })
            .format
            .clone()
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
                    runtime.tasks.values().any(|slot| {
                        &slot.server_id == server_id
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
        let format = self.current_log_format(server_id).await;
        Ok(match format {
            Some(format) => AutomationLogFormat {
                status: format.status(),
                prefix: Some(format.prefix_pattern().to_owned()),
            },
            None => AutomationLogFormat {
                status: LogFormatStatus::Unknown,
                prefix: None,
            },
        })
    }

    /// 规则测试：和执行时一样，按这台服务器当前的格式去掉前缀再匹配。
    pub(super) async fn pattern_test(
        &self,
        server_id: &str,
        pattern: &str,
        lines: Vec<String>,
    ) -> Result<PatternTest, AutomationServiceError> {
        self.server_dir(server_id).await?;
        let format = self.current_log_format(server_id).await;
        let lines: Vec<String> = lines
            .into_iter()
            .take(PATTERN_TEST_MAX_LINES)
            .map(|line| line.chars().take(PATTERN_TEST_MAX_CHARS).collect())
            .collect();
        Ok(test_pattern(pattern, &lines, format.as_deref()))
    }
}
