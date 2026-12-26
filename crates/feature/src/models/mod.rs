//! `feature` 内跨模块复用的稳定数据模型。
//!
//! 领域服务、错误和仅供实现使用的传输结构继续由各自模块维护。

mod download_link;
mod task;

pub use download_link::{BaseDownloadLinks, DownloadLink, TypeDownloadLinks};
pub use sealantern_contract::java::JavaInfo;
pub use sealantern_contract::settings::{
    AppPreferences, AppSettings, CURRENT_CONFIG_VERSION, DEFAULT_ACRYLIC_BLUR_LEVEL,
    DEFAULT_TUNNEL_JOIN_PORT, DEFAULT_TUNNEL_LINK_LIFETIME, InstanceRegistrySection, SettingsGroup,
    SettingsValidationError, TUNNEL_LINK_LIFETIMES,
};
pub use sealantern_contract::settings::{
    NullablePatch, PartialAppPreferences, PartialAppSettings, PreferencesUpdateResult, UpdateResult,
};
pub use task::{TaskProgressResponse, TaskStatus};

#[deprecated(note = "请使用 crate::download_link::LinkManager")]
pub use crate::download_link::LinkManager;
