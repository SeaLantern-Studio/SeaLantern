//! 自动任务对服务器的操作，抽成一个小接口，测试时可以换成假的服务器。

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use sealantern_contract::server::ServerState;
use sealantern_core::instance::InstanceId;
use tokio::sync::broadcast;

use crate::port::{ServerService, SettingsService};
use crate::service::{CoreServerService, CoreSettingsService, LogEvent, subscribe_log_events};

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
    async fn send_command(&self, server_id: &str, command: &str) -> Result<(), HostError>;
    /// 订阅所有服务器的控制台输出（等待启动完成、监听事件用）。
    fn subscribe_logs(&self) -> broadcast::Receiver<LogEvent>;
    /// 每个任务最多保留几条未执行记录（全局设置）。
    async fn skip_keep(&self) -> u32;
}

/// 软件里真实的服务器。
pub struct ServerHost {
    pub(crate) server: Arc<CoreServerService>,
    pub(crate) settings: Arc<CoreSettingsService>,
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

    async fn send_command(&self, server_id: &str, command: &str) -> Result<(), HostError> {
        Ok(self
            .server
            .send_command(&instance_id(server_id)?, command)
            .await?)
    }

    fn subscribe_logs(&self) -> broadcast::Receiver<LogEvent> {
        subscribe_log_events()
    }

    async fn skip_keep(&self) -> u32 {
        self.settings
            .get()
            .await
            .map(|settings| settings.automation_skip_keep)
            .unwrap_or(500)
            .clamp(1, 100_000)
    }
}
