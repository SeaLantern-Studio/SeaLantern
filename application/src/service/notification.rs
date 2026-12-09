//! 系统通知：各功能共用的发送入口。
//!
//! 只有桌面端软件能发系统通知，它在启动时接上 [`SystemNotifier`]；独立服务端没有，
//! 发送时什么都不做并返回“没发出”。点开通知后做什么由发出它的功能自己在桌面端注册，
//! 这里不管。

use std::sync::{Arc, OnceLock};

use sealantern_contract::notification::SystemNotification;

const TARGET: &str = "sealantern.application.notification";

/// 真正发系统通知的一方（桌面端）。
pub trait SystemNotifier: Send + Sync + 'static {
    fn notify(&self, notification: SystemNotification);
}

/// 系统通知的发送入口。
#[derive(Default)]
pub struct SystemNotifications {
    notifier: OnceLock<Arc<dyn SystemNotifier>>,
}

impl SystemNotifications {
    /// 桌面端启动时接上。只能接一次。
    pub fn set_notifier(&self, notifier: Arc<dyn SystemNotifier>) {
        if self.notifier.set(notifier).is_err() {
            tracing::warn!(target: TARGET, "system notifier already set");
        }
    }

    /// 发一条系统通知；没有桌面时不发，返回 `false`。
    pub fn notify(&self, notification: SystemNotification) -> bool {
        match self.notifier.get() {
            Some(notifier) => {
                notifier.notify(notification);
                true
            }
            None => false,
        }
    }
}
