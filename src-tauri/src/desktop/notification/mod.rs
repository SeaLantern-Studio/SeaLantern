//! 系统通知：发送，以及把点击交回给发出它的功能。
//!
//! 各功能在桌面端决定要发系统通知时调用 [`show`]（应用层只说发生了什么，发不发系统通知
//! 由桌面端决定）。通知里带着发送方的 `kind` 和 `data`；点开时找到这个 `kind` 用 [`on_click`] 注册的处理函数，把 `data`
//! 交给它，其他什么都不做（要不要打开窗口、去哪个页面由该功能自己决定）。

mod app_id;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use tauri::{AppHandle, Manager};
use tauri_plugin_notification::NotificationExt;

const TARGET: &str = "sealantern.tauri.notification";
const EXTRA_KIND: &str = "kind";
const EXTRA_DATA: &str = "data";

/// 要发出的一条系统通知。
///
/// 点开时把 `data` 原样交给 `kind` 对应的功能处理（由该功能自己注册），
/// 通知本身不决定点开后做什么。
#[derive(Debug, Clone)]
pub struct SystemNotification {
    pub title: String,
    pub body: String,
    /// 发出通知的功能，例如 `automation`。
    pub kind: String,
    /// 点开时交回给该功能的内容，格式由该功能自己定（通常是 JSON 文本）。
    pub data: String,
}

type ClickHandler = Arc<dyn Fn(&AppHandle, &str) + Send + Sync>;

/// 各功能注册的点击处理函数，按 `kind` 找。
#[derive(Default)]
struct ClickHandlers(Mutex<HashMap<String, ClickHandler>>);

impl ClickHandlers {
    fn get(&self, kind: &str) -> Option<ClickHandler> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(kind)
            .cloned()
    }
}

/// 启动时调用，要在发第一条通知之前：之前发出的通知点了不会报告。
pub fn setup(app: &AppHandle) {
    app.manage(ClickHandlers::default());
    let handle = app.clone();
    let registered = app.notification().on_action(move |performed| {
        // 插件把点通知本身报成 "tap"，其他的是通知上的按钮
        if performed.action_id() != "tap" {
            return;
        }
        let Some(extra) = performed
            .notification()
            .map(|notification| notification.extra())
        else {
            return;
        };
        let text = |key: &str| {
            extra
                .get(key)
                .and_then(|value| value.as_str())
                .unwrap_or_default()
        };
        let kind = text(EXTRA_KIND);
        match handle.state::<ClickHandlers>().get(kind) {
            Some(handler) => handler(&handle, text(EXTRA_DATA)),
            None => tracing::debug!(target: TARGET, kind, "no click handler for notification"),
        }
    });
    if let Err(error) = registered {
        tracing::warn!(target: TARGET, %error, "failed to listen for notification clicks");
    }
}

/// 注册某类通知被点开时的处理函数，收到的是发送时的 `data`。同一类再注册会替换。
pub fn on_click(
    app: &AppHandle,
    kind: &str,
    handler: impl Fn(&AppHandle, &str) + Send + Sync + 'static,
) {
    app.state::<ClickHandlers>()
        .0
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(kind.to_owned(), Arc::new(handler));
}

/// 发一条系统通知。
pub fn show(app: &AppHandle, notification: &SystemNotification) {
    app_id::ensure(app);
    let shown = app
        .notification()
        .builder()
        .title(&notification.title)
        .body(&notification.body)
        .extra(EXTRA_KIND, &notification.kind)
        .extra(EXTRA_DATA, &notification.data)
        .show();
    if let Err(error) = shown {
        tracing::warn!(target: TARGET, %error, "failed to show notification");
    }
}
