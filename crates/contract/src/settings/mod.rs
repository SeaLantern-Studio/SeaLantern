//! 设置相关契约模型。

mod app;
mod app_update;
mod models;
mod preferences;
mod registry;

pub use app::{
    AUTOMATION_SKIP_KEEP_MAX, AppSettings, CURRENT_CONFIG_VERSION, DEFAULT_ACRYLIC_BLUR_LEVEL,
    DEFAULT_TUNNEL_JOIN_PORT, DEFAULT_TUNNEL_LINK_LIFETIME, DOWNLOAD_CONNECTIONS_FIELD,
    NUMBER_LIMITS, NumberLimit, SettingsGroup, SettingsValidationError, TUNNEL_LINK_LIFETIMES,
};
pub use app_update::{
    NullablePatch, PartialAppPreferences, PartialAppSettings, PreferencesUpdateResult, UpdateResult,
};
pub use models::*;
pub use preferences::AppPreferences;
pub use registry::{InstanceRegistrySection, UnverifiedTrustEntry};
