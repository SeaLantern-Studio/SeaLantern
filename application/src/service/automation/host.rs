//! 自动任务对服务器的操作，抽成一个小接口，测试时可以换成假的服务器。

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use sealantern_contract::BackupServiceError;
use sealantern_contract::backup::{BackupContentType, CreateBackupRequest};
use sealantern_contract::server::ServerState;
use sealantern_contract::settings::AUTOMATION_SKIP_KEEP_MAX;
use sealantern_core::instance::InstanceId;
use sealantern_feature::server::log::LogSource;
use tokio::sync::broadcast;

use crate::port::{BackupService, ServerService, SettingsService};
use crate::service::{
    CoreBackupService, CoreServerService, CoreSettingsService, LogEvent, ServerLifecycleEvent,
    subscribe_log_events,
};

/// 服务器操作失败，`detail` 只用于记录和展示原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostError {
    pub detail: String,
}

impl<E: std::fmt::Display> From<E> for HostError {
    fn from(error: E) -> Self {
        Self { detail: error.to_string() }
    }
}

/// 自动任务需要的服务器能力。
#[async_trait]
pub trait AutomationHost: Send + Sync + 'static {
    /// 服务器进程是否在运行（包括正在启动、正在停止）。
    async fn is_running(&self, server_id: &str) -> Result<bool, HostError>;
    async fn start(&self, server_id: &str) -> Result<(), HostError>;
    /// 优雅停止，`force_after` 后强制结束；为空时一直等。
    async fn stop(&self, server_id: &str, force_after: Option<Duration>) -> Result<(), HostError>;
    async fn restart(&self, server_id: &str) -> Result<(), HostError>;
    /// 服务器现在的进程是第几次启动的（[`ServerLifecycleEvent::run`]）；没有进程时为空。
    fn current_run(&self, server_id: &str) -> Option<u64>;
    async fn send_command(&self, server_id: &str, command: &str) -> Result<(), HostError>;
    /// 订阅所有服务器的控制台输出（等待启动完成、监听事件用）。
    fn subscribe_logs(&self) -> broadcast::Receiver<LogEvent>;
    /// 订阅所有服务器的进程状态变化（启动、停止、异常退出）。
    fn subscribe_lifecycle(&self) -> broadcast::Receiver<ServerLifecycleEvent>;
    /// 备份服务器（必须已停止），返回备份文件名。
    async fn backup(
        &self,
        server_id: &str,
        contents: &[BackupContentType],
    ) -> Result<String, HostError>;
    /// 在控制台里写一行 Sea Lantern 来源的说明。
    async fn console_note(&self, server_id: &str, line: String);
    /// 每个任务最多保留几条未执行记录（全局设置）。
    async fn skip_keep(&self) -> u32;
    /// 软件的语言（全局设置），控制台说明行用。
    async fn language(&self) -> String;
}

/// 软件里真实的服务器。
pub struct ServerHost {
    pub(crate) server: Arc<CoreServerService>,
    pub(crate) settings: Arc<CoreSettingsService>,
    pub(crate) backup: Arc<CoreBackupService>,
}

fn instance_id(server_id: &str) -> Result<InstanceId, HostError> {
    InstanceId::new(server_id).map_err(HostError::from)
}

#[async_trait]
impl AutomationHost for ServerHost {
    async fn is_running(&self, server_id: &str) -> Result<bool, HostError> {
        let snapshot = self.server.status(&instance_id(server_id)?).await?;
        Ok(snapshot.state != ServerState::Stopped)
    }

    async fn start(&self, server_id: &str) -> Result<(), HostError> {
        Ok(self.server.start(&instance_id(server_id)?).await?)
    }

    async fn stop(&self, server_id: &str, force_after: Option<Duration>) -> Result<(), HostError> {
        Ok(self
            .server
            .stop_with_timeout(&instance_id(server_id)?, force_after)
            .await?)
    }

    async fn restart(&self, server_id: &str) -> Result<(), HostError> {
        Ok(self.server.restart(&instance_id(server_id)?).await?)
    }

    fn current_run(&self, server_id: &str) -> Option<u64> {
        self.server.current_run(server_id)
    }

    async fn send_command(&self, server_id: &str, command: &str) -> Result<(), HostError> {
        Ok(self
            .server
            .send_command(&instance_id(server_id)?, command)
            .await?)
    }

    fn subscribe_logs(&self) -> broadcast::Receiver<LogEvent> {
        subscribe_log_events()
    }

    fn subscribe_lifecycle(&self) -> broadcast::Receiver<ServerLifecycleEvent> {
        self.server.subscribe_lifecycle()
    }

    async fn backup(
        &self,
        server_id: &str,
        contents: &[BackupContentType],
    ) -> Result<String, HostError> {
        // 失败原因写进执行记录，按软件语言说（备份服务的错误原文是英文的）
        let language = self.language().await;
        let explain = |error: BackupServiceError| {
            let code = serde_json::to_value(error)
                .ok()
                .and_then(|value| value.as_str().map(str::to_owned))
                .unwrap_or_default();
            let key = format!("automation.backup_error_{code}");
            HostError {
                detail: if sealantern_i18n::has(&language, &key) {
                    sealantern_i18n::t(&language, &key, &[])
                } else {
                    error.to_string()
                },
            }
        };
        // 格式和压缩级别用这个服务器备份设置里的默认值
        let settings = self.backup.settings(server_id).await.map_err(explain)?;
        let item = self
            .backup
            .create(CreateBackupRequest {
                server_id: server_id.to_owned(),
                contents: contents.to_vec(),
                format: settings.default_format,
                compression_level: settings.compression_level,
                name: None,
            })
            .await
            .map_err(explain)?;
        Ok(item.name)
    }

    async fn console_note(&self, server_id: &str, line: String) {
        if let Ok(id) = instance_id(server_id) {
            self.server
                .append_console_note(&id, LogSource::Automation, line)
                .await;
        }
    }

    async fn skip_keep(&self) -> u32 {
        // 保存时已经校验过范围；手改配置文件写出范围的仍按上下限算
        self.settings
            .get()
            .await
            .unwrap_or_default()
            .automation_skip_keep
            .clamp(1, AUTOMATION_SKIP_KEEP_MAX)
    }

    async fn language(&self) -> String {
        self.settings
            .get()
            .await
            .map(|settings| settings.language)
            .unwrap_or_default()
    }
}
