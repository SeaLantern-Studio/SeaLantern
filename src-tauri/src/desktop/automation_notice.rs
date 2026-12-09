//! 自动任务在桌面端的提醒处理：前台判断，以及点开自动任务发的系统通知之后打开对应记录。
//!
//! - 软件在前台（主窗口显示且有焦点）时，提醒和“桌面通知”动作改成页面提示，
//!   判断由自动任务自己做，这里只回答“在不在前台”（[`TauriForeground`]）；
//! - 系统通知由通用的通知模块发（[`super::notification`]）。点开自动任务的通知后显示主窗口
//!   （轻量模式下会重建窗口），要打开的记录先存在 [`AutomationNoticeState`] 里，前端起来后
//!   或收到 `automation-open` 事件时用 `take_automation_open_target` 取走，再切到对应页面。

use std::sync::{Arc, Mutex};

use sealantern_application::service::ForegroundCheck;
use sealantern_contract::automation::OpenTarget;
use tauri::{AppHandle, Emitter, Manager};

use super::notification;
use super::window_state::MAIN_WINDOW_LABEL;

const TARGET: &str = "sealantern.tauri.automation_notice";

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

/// 启动时调用（在通用通知模块的 `setup` 之后）：管理状态，处理自动任务通知的点击。
pub fn setup(app: &AppHandle) {
    app.manage(AutomationNoticeState::default());
    notification::on_click(app, OpenTarget::NOTIFICATION_KIND, |handle, data| {
        let target = match serde_json::from_str::<OpenTarget>(data) {
            Ok(target) => target,
            Err(error) => {
                tracing::warn!(target: TARGET, %error, "invalid automation notification data");
                return;
            }
        };
        handle.state::<AutomationNoticeState>().put(target);
        super::tray::show_main_window(handle);
        if let Err(error) = handle.emit("automation-open", ()) {
            tracing::warn!(target: TARGET, %error, "failed to emit automation-open");
        }
    });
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

/// 给自动任务引擎回答“软件在不在前台”。
pub struct TauriForeground {
    app: AppHandle,
}

impl TauriForeground {
    pub fn new(app: AppHandle) -> Arc<Self> {
        Arc::new(Self { app })
    }
}

impl ForegroundCheck for TauriForeground {
    fn is_foreground(&self) -> bool {
        is_foreground(&self.app)
    }
}

/// 前端起来后、或收到 `automation-open` 后取走点开通知要打开的记录。
#[tauri::command]
pub fn take_automation_open_target(
    state: tauri::State<'_, AutomationNoticeState>,
) -> Option<OpenTarget> {
    state.take()
}
