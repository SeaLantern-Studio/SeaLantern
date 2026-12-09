//! 系统通知端口：真正发系统通知的一方（桌面端）实现，启动时接到
//! [`SystemNotifications`](crate::service::SystemNotifications) 上。

use sealantern_contract::notification::SystemNotification;

/// 发系统通知。只有桌面端软件提供；独立服务端没有。
pub trait SystemNotifier: Send + Sync + 'static {
    fn notify(&self, notification: SystemNotification);
}
