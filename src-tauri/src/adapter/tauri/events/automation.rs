//! 自动任务事件转发：把提醒和状态变化推给前端。
//!
//! - `automation-notice`：执行失败、没执行（[`AutomationNotice`]）；
//! - `automation-changed`：某个任务的进度、状态有变化，前端据此刷新。

use sealantern_application::services::AppServices;
use tauri::{AppHandle, Emitter};
use tokio::sync::broadcast::{Receiver, error::RecvError};

const TARGET: &str = "sealantern.tauri.automation";

/// 启动两个转发任务；它们随应用进程结束。
pub fn forward(app: AppHandle, services: &AppServices) {
    let automation = services.automation();
    spawn_forwarder(app.clone(), "automation-notice", automation.subscribe_notices());
    spawn_forwarder(app, "automation-changed", automation.subscribe_changes());
}

fn spawn_forwarder<T>(app: AppHandle, event: &'static str, mut receiver: Receiver<T>)
where
    T: Clone + serde::Serialize + Send + 'static,
{
    tauri::async_runtime::spawn(async move {
        loop {
            match receiver.recv().await {
                Ok(payload) => {
                    if let Err(error) = app.emit(event, &payload) {
                        tracing::warn!(target: TARGET, event, error = %error, "failed to emit automation event");
                    }
                }
                Err(RecvError::Lagged(skipped)) => {
                    tracing::warn!(target: TARGET, event, skipped, "automation event forwarder lagged");
                }
                Err(RecvError::Closed) => break,
            }
        }
    });
}
