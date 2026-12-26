pub mod instance;
pub mod server;
pub mod settings;

pub use crate::models::{
    AppPreferences, AppSettings, JavaInfo, NullablePatch, PartialAppPreferences,
    PartialAppSettings, PreferencesUpdateResult, SettingsGroup, UpdateResult,
};
pub use settings::{SettingsError, SettingsManager};

pub use server::{ConfigEntry, ServerProperties, ServerPropertiesError, ServerPropertiesManager};
