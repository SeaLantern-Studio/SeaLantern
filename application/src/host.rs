//! 宿主能力：启动后端的程序（桌面软件、独立服务端……）有哪些能力。
//!
//! 由入口（composition root）在搭建服务时说明（[`crate::services::AppServices::build`]），
//! 之后不变。需要的服务在构造时拿到，或者从 `AppServices::host_capabilities` 读。
//!
//! 能力之间不互斥：每一项各自说明有没有。比如以后桌面软件同时开网页访问，就是「有桌面」和
//! 「网页访问」都有，不能做成「桌面还是服务端」二选一。只放有地方用到的能力，用到再加一项。

/// 宿主有哪些能力。默认什么都没有（独立服务端现在就是这样）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HostCapabilities {
    /// 有桌面：能弹系统通知、显示窗口。自动任务的「桌面通知」动作只在有桌面时发通知，
    /// 没有时这一步记为跳过。
    pub desktop: bool,
}

impl HostCapabilities {
    /// 桌面软件（Tauri）。
    pub const DESKTOP: Self = Self { desktop: true };
}
