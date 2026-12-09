//! 系统通知：发送，以及把点击交回给发出它的功能。
//!
//! 各功能通过 [`SystemNotifications`](sealantern_application::service::SystemNotifications)
//! 发通知，这里是它在桌面端的实现（[`TauriSystemNotifier`]）。通知里带着发送方的
//! `kind` 和 `data`；点开时找到这个 `kind` 用 [`on_click`] 注册的处理函数，把 `data`
//! 交给它，其他什么都不做（要不要打开窗口、去哪个页面由该功能自己决定）。

mod app_id;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use sealantern_application::service::SystemNotifier;
use sealantern_contract::notification::SystemNotification;
use tauri::{AppHandle, Manager};
use tauri_plugin_notification::NotificationExt;

const TARGET: &str = "sealantern.tauri.notification";
const EXTRA_KIND: &str = "kind";
const EXTRA_DATA: &str = "data";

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

/// 桌面端的系统通知实现，启动时接到应用层的发送入口上。
pub struct TauriSystemNotifier {
    app: AppHandle,
}

impl TauriSystemNotifier {
    pub fn new(app: AppHandle) -> Arc<Self> {
        Arc::new(Self { app })
    }
}

impl SystemNotifier for TauriSystemNotifier {
    fn notify(&self, notification: SystemNotification) {
        show(&self.app, &notification);
    }
}
