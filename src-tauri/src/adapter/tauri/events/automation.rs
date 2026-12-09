//! 自动任务事件转发：把提醒和状态变化推给前端。
//!
//! - `automation-notice`：执行失败、没执行（[`AutomationNotice`]），前端弹页面提示。
//!   任务设成系统通知、软件又不在前台时改发系统通知（走通用的系统通知入口）；
//! - `automation-message`：“桌面通知”动作在前台时的页面提示（引擎决定发哪种）；
//! - `automation-changed`：某个任务的进度、状态有变化，前端据此刷新。

use sealantern_application::port::{AutomationService, InstanceService, SettingsService};
use sealantern_application::services::AppServices;
use sealantern_contract::automation::{AutomationNotice, OpenTarget};
use sealantern_contract::notification::SystemNotification;
use sealantern_core::instance::InstanceId;
use tauri::{AppHandle, Emitter};
use tokio::sync::broadcast::{Receiver, error::RecvError};

use crate::desktop::automation_notice::{self, TauriForeground};
use crate::desktop::automation_text::Texts;

const TARGET: &str = "sealantern.tauri.automation";

/// 启动转发任务；它们随应用进程结束。
pub fn forward(app: AppHandle, services: &AppServices) {
    let automation = services.automation();
    automation.set_foreground_check(TauriForeground::new(app.clone()));
    spawn_notice_forwarder(app.clone(), services.clone(), automation.subscribe_notices());
    spawn_forwarder(app.clone(), "automation-message", automation.subscribe_messages());
    spawn_forwarder(app, "automation-changed", automation.subscribe_changes());
}

fn spawn_notice_forwarder(
    app: AppHandle,
    services: AppServices,
    mut receiver: Receiver<AutomationNotice>,
) {
    tauri::async_runtime::spawn(async move {
        loop {
            match receiver.recv().await {
                Ok(notice) => {
                    if notice.wants_system() && !automation_notice::is_foreground(&app) {
                        show_system_notice(&services, &notice).await;
                    } else if let Err(error) = app.emit("automation-notice", &notice) {
                        tracing::warn!(target: TARGET, error = %error, "failed to emit automation notice");
                    }
                }
                Err(RecvError::Lagged(skipped)) => {
                    tracing::warn!(target: TARGET, skipped, "automation notice forwarder lagged");
                }
                Err(RecvError::Closed) => break,
            }
        }
    });
}

/// 按软件当前的语言拼好文字，发系统通知。
async fn show_system_notice(services: &AppServices, notice: &AutomationNotice) {
    let server_id = match notice {
        AutomationNotice::Failed { server_id, .. }
        | AutomationNotice::Skipped { server_id, .. } => server_id,
    };
    let server_name = match InstanceId::new(server_id) {
        Ok(id) => services
            .instance()
            .find(&id)
            .await
            .ok()
            .flatten()
            .map(|instance| instance.name),
        Err(_) => None,
    }
    .unwrap_or_else(|| server_id.clone());
    let language = services
        .settings()
        .get()
        .await
        .map(|settings| settings.language)
        .unwrap_or_default();
    let (title, body) = Texts::new(&language).notice(notice, &server_name);
    services.notifications().notify(SystemNotification {
        title,
        body,
        kind: OpenTarget::NOTIFICATION_KIND.to_owned(),
        data: serde_json::to_string(&OpenTarget::for_notice(notice)).unwrap_or_default(),
    });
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
