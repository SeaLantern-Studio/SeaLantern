//! 设置相关契约模型。

mod app;
mod app_update;
mod models;
mod registry;

pub use app::{
    AUTOMATION_SKIP_KEEP_MAX, AppSettings, CURRENT_CONFIG_VERSION, ConsoleLogStyle,
    DEFAULT_ACRYLIC_BLUR_LEVEL, DEFAULT_TUNNEL_JOIN_PORT, DEFAULT_TUNNEL_LINK_LIFETIME,
    DOWNLOAD_CONNECTIONS_FIELD, NUMBER_LIMITS, NumberLimit, SettingsGroup, SettingsValidationError,
    TUNNEL_LINK_LIFETIMES,
};
pub use app_update::{NullablePatch, PartialAppSettings, UpdateResult};
pub use models::*;
pub use registry::InstanceRegistrySection;
