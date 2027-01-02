//! 自动任务事件转发：把要告诉用户的事和状态变化推给前端。
//!
//! - `automation-notice`：执行失败、没执行、“桌面通知”动作（[`AutomationNoticeView`]：
//!   按软件语言拼好的标题、正文和点开要打开的记录，页面直接显示）。
//!   发系统通知还是页面提示在这里决定（[`deliver_by_system`]），引擎不知道前台；
//! - `automation-changed`：某个任务的进度、状态有变化，前端据此刷新。

use sealantern_application::port::{AutomationService, InstanceService, SettingsService};
use sealantern_application::services::AppServices;
use sealantern_contract::automation::{AutomationNotice, AutomationNoticeView, OpenTarget};
use sealantern_core::instance::InstanceId;
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::broadcast::{Receiver, error::RecvError};

use crate::desktop::automation_notice;
use crate::desktop::automation_text::Texts;
use crate::desktop::notification::{self, SystemNotification};

const TARGET: &str = "sealantern.tauri.automation";

/// 启动转发任务；它们随应用进程结束。
pub fn forward(app: AppHandle, services: &AppServices) {
    let automation = services.automation();
    spawn_notice_forwarder(app.clone(), services.clone(), automation.subscribe_notices());
    // 已经订阅了才说准备好：调度器先于这里启动，之前的提醒存着，这时补发给已经订阅的
    automation.notices_ready();
    spawn_forwarder(app, "automation-changed", automation.subscribe_changes());
}

/// 想要系统通知、软件又不在前台时发系统通知，否则发页面提示。
fn deliver_by_system(wants_system: bool, foreground: bool) -> bool {
    wants_system && !foreground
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
                    let foreground = automation_notice::is_foreground(&app);
                    let view = notice_view(&services, notice).await;
                    if deliver_by_system(view.notice.wants_system(), foreground) {
                        show_system_notice(&app, &view);
                    } else {
                        let ready = app
                            .state::<automation_notice::PageNotices>()
                            .offer(view, automation_notice::is_visible(&app));
                        for view in ready {
                            if let Err(error) = app.emit("automation-notice", &view) {
                                tracing::warn!(target: TARGET, error = %error, "failed to emit automation notice");
                            }
                        }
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

/// 按软件当前的语言拼好标题和正文，算好点开要打开的记录。
async fn notice_view(services: &AppServices, notice: AutomationNotice) -> AutomationNoticeView {
    let server_id = notice.server_id();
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
    .unwrap_or_else(|| server_id.to_owned());
    let language = services
        .settings()
        .preferences()
        .await
        .map(|preferences| preferences.language)
        .unwrap_or_default();
    let (title, body) = Texts::new(&language).notice(&notice, &server_name);
    let target = OpenTarget::for_notice(&notice);
    AutomationNoticeView { notice, title, body, target }
}

/// 发系统通知。
fn show_system_notice(app: &AppHandle, view: &AutomationNoticeView) {
    let notification = SystemNotification {
        title: view.title.clone(),
        body: view.body.clone(),
        kind: automation_notice::NOTIFICATION_KIND.to_owned(),
        data: serde_json::to_string(&view.target).unwrap_or_default(),
    };
    notification::show(app, &notification);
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

#[cfg(test)]
mod tests {
    use super::deliver_by_system;

    #[test]
    fn system_notification_only_when_wanted_and_in_the_background() {
        assert!(deliver_by_system(true, false));
        assert!(!deliver_by_system(true, true));
        assert!(!deliver_by_system(false, false));
        assert!(!deliver_by_system(false, true));
    }
}
