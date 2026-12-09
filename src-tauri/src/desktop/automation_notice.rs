//! 自动任务的系统通知：执行失败、未执行的提醒（任务设成了系统通知时），
//! 以及“桌面通知”动作，共用这里的发送逻辑。
//!
//! - 软件在前台（主窗口显示且有焦点）时不发系统通知，交给页面提示；
//! - 不在前台时发系统通知。点开后显示主窗口（轻量模式下会重建窗口），
//!   要打开的记录先存在 [`AutomationNoticeState`] 里，前端起来后或收到
//!   `automation-open` 事件时用 `take_automation_open_target` 取走，再切到对应页面。

use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use sealantern_application::service::DesktopNotifier;
use sealantern_contract::automation::{AutomationMessage, AutomationNotice};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_notification::NotificationExt;

use super::window_state::MAIN_WINDOW_LABEL;

const TARGET: &str = "sealantern.tauri.automation_notice";
/// 通知里附带的要打开的记录。
const EXTRA_TARGET: &str = "automation_target";

/// 点开通知后要打开的记录，和页面提示“查看”跳转用的参数一致。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenTarget {
    pub server_id: String,
    pub task_id: String,
    /// `runs`（执行记录）或 `skipped`（未执行）。
    pub view: String,
    pub at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_id: Option<String>,
}

impl OpenTarget {
    pub fn for_notice(notice: &AutomationNotice) -> Self {
        match notice {
            AutomationNotice::Failed {
                server_id,
                task_id,
                run_id,
                run_started_at,
                ..
            } => Self {
                server_id: server_id.clone(),
                task_id: task_id.clone(),
                view: "runs".into(),
                at: *run_started_at,
                run_id: Some(run_id.clone()),
                skip_id: None,
            },
            AutomationNotice::Skipped { server_id, task_id, skip, .. } => Self {
                server_id: server_id.clone(),
                task_id: task_id.clone(),
                view: "skipped".into(),
                at: skip.at,
                run_id: None,
                skip_id: Some(skip.id.clone()),
            },
        }
    }

    fn for_message(message: &AutomationMessage) -> Self {
        Self {
            server_id: message.server_id.clone(),
            task_id: message.task_id.clone(),
            view: "runs".into(),
            at: message.run_started_at,
            run_id: Some(message.run_id.clone()),
            skip_id: None,
        }
    }
}

/// 点开通知后还没被前端取走的记录。
#[derive(Default)]
pub struct AutomationNoticeState {
    pending: Mutex<Option<OpenTarget>>,
}

impl AutomationNoticeState {
    pub fn take(&self) -> Option<OpenTarget> {
        self.pending.lock().ok()?.take()
    }

    fn put(&self, target: OpenTarget) {
        if let Ok(mut pending) = self.pending.lock() {
            *pending = Some(target);
        }
    }
}

/// 启动时调用：管理状态，接收通知的点击。点击处理要在发第一条通知之前注册，
/// 之前发出的通知点了不会报告。
pub fn setup(app: &AppHandle) {
    app.manage(AutomationNoticeState::default());
    let handle = app.clone();
    let registered = app.notification().on_action(move |performed| {
        if performed.action_id() != "tap" {
            return;
        }
        let Some(target) = performed
            .notification()
            .and_then(|notification| notification.extra().get(EXTRA_TARGET))
            .and_then(|value| serde_json::from_value::<OpenTarget>(value.clone()).ok())
        else {
            return;
        };
        handle.state::<AutomationNoticeState>().put(target);
        super::tray::show_main_window(&handle);
        if let Err(error) = handle.emit("automation-open", ()) {
            tracing::warn!(target: TARGET, %error, "failed to emit automation-open");
        }
    });
    if let Err(error) = registered {
        tracing::warn!(target: TARGET, %error, "failed to listen for notification clicks");
    }
}

/// 软件在前台：主窗口显示着、没最小化、有焦点。
pub fn is_foreground(app: &AppHandle) -> bool {
    app.get_webview_window(MAIN_WINDOW_LABEL)
        .is_some_and(|window| {
            window.is_visible().unwrap_or(false)
                && !window.is_minimized().unwrap_or(false)
                && window.is_focused().unwrap_or(false)
        })
}

/// 发一条系统通知，点开时打开 `target`。
pub fn show(app: &AppHandle, title: &str, body: &str, target: &OpenTarget) {
    super::notification_id::ensure(app);
    let shown = app
        .notification()
        .builder()
        .title(title)
        .body(body)
        .extra(EXTRA_TARGET, target)
        .show();
    if let Err(error) = shown {
        tracing::warn!(target: TARGET, %error, "failed to show notification");
    }
}

/// “桌面通知”动作：在前台时交给页面提示（`automation-message`），否则发系统通知。
pub struct TauriNotifier {
    app: AppHandle,
}

impl TauriNotifier {
    pub fn new(app: AppHandle) -> Arc<Self> {
        Arc::new(Self { app })
    }
}

impl DesktopNotifier for TauriNotifier {
    fn notify(&self, message: AutomationMessage) {
        if is_foreground(&self.app) {
            if let Err(error) = self.app.emit("automation-message", &message) {
                tracing::warn!(target: TARGET, %error, "failed to emit automation-message");
            }
            return;
        }
        show(&self.app, &message.title, &message.body, &OpenTarget::for_message(&message));
    }
}

/// 前端起来后、或收到 `automation-open` 后取走点开通知要打开的记录。
#[tauri::command]
pub fn take_automation_open_target(
    state: tauri::State<'_, AutomationNoticeState>,
) -> Option<OpenTarget> {
    state.take()
}
