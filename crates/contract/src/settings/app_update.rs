//! 应用设置的部分更新模型。

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::download::DownloadConnectionLimits;
use crate::java::JavaInfo;
use crate::proxy::ProxySettings;

use super::{AppPreferences, SettingsGroup};

/// 可空设置字段的部分更新值。
///
/// `Unchanged` 表示请求未包含该字段，`Set(None)` 表示显式清空，
/// `Set(Some(value))` 表示写入新值。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NullablePatch<T> {
    #[default]
    Unchanged,
    Set(Option<T>),
}

impl<T> NullablePatch<T> {
    pub fn set(value: T) -> Self {
        Self::Set(Some(value))
    }

    pub fn clear() -> Self {
        Self::Set(None)
    }

    pub fn is_unchanged(&self) -> bool {
        matches!(self, Self::Unchanged)
    }
}

impl<T: Serialize> Serialize for NullablePatch<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Unchanged => serializer.serialize_none(),
            Self::Set(value) => value.serialize(serializer),
        }
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for NullablePatch<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Option::<T>::deserialize(deserializer).map(Self::Set)
    }
}

/// 部分更新请求，只合并请求中明确包含的字段。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct PartialAppPreferences {
    pub close_servers_on_exit: Option<bool>,
    pub close_servers_on_update: Option<bool>,
    pub auto_accept_eula: Option<bool>,
    pub close_action: Option<String>,
    #[serde(default, skip_serializing_if = "NullablePatch::is_unchanged")]
    pub auto_lightweight_minutes: NullablePatch<u32>,

    pub proxy: Option<ProxySettings>,
    pub download_connections: Option<DownloadConnectionLimits>,

    pub default_max_memory: Option<u32>,
    pub default_min_memory: Option<u32>,
    pub default_port: Option<u16>,
    pub default_java_path: Option<String>,
    pub default_jvm_args: Option<String>,
    pub cached_java_list: Option<Vec<JavaInfo>>,

    pub console_font_size: Option<u32>,
    pub console_font_family: Option<String>,
    pub console_letter_spacing: Option<i32>,
    pub max_log_lines: Option<u32>,
    pub console_drop_empty_line: Option<bool>,

    pub automation_skip_keep: Option<u32>,

    pub background_image: Option<String>,
    pub background_opacity: Option<f32>,
    pub background_blur: Option<u32>,
    pub background_brightness: Option<f32>,
    pub background_size: Option<String>,
    pub acrylic_enabled: Option<bool>,
    pub acrylic_blur_level: Option<String>,
    pub theme: Option<String>,
    pub color: Option<String>,
    pub font_size: Option<u32>,
    pub font_family: Option<String>,
    pub minimal_mode: Option<bool>,

    #[serde(default, skip_serializing_if = "NullablePatch::is_unchanged")]
    pub window_width: NullablePatch<u32>,
    #[serde(default, skip_serializing_if = "NullablePatch::is_unchanged")]
    pub window_height: NullablePatch<u32>,
    #[serde(default, skip_serializing_if = "NullablePatch::is_unchanged")]
    pub window_x: NullablePatch<i32>,
    #[serde(default, skip_serializing_if = "NullablePatch::is_unchanged")]
    pub window_y: NullablePatch<i32>,
    #[serde(default, skip_serializing_if = "NullablePatch::is_unchanged")]
    pub window_maximized: NullablePatch<bool>,

    pub language: Option<String>,
    #[serde(default, skip_serializing_if = "NullablePatch::is_unchanged")]
    pub locales_base_url: NullablePatch<String>,
    pub developer_mode: Option<bool>,
    pub last_run_path: Option<String>,
    pub agreed_to_terms: Option<bool>,

    pub tunnel_relay_url: Option<String>,
    pub tunnel_join_port: Option<u16>,
    pub tunnel_join_uri: Option<String>,
    pub tunnel_host_link_lifetime: Option<String>,
    #[serde(default, skip_serializing_if = "NullablePatch::is_unchanged")]
    pub tunnel_host_max_players: NullablePatch<u32>,

    pub plugin_allowed_commands: Option<Vec<String>>,
    pub plugin_blocked_commands: Option<Vec<String>>,
}

/// 历史名称别名，迁移调用方后可删除。
pub type PartialAppSettings = PartialAppPreferences;

impl PartialAppPreferences {
    /// 将部分更新合并到 `target`。
    pub fn merge_into(&self, target: &mut AppPreferences) {
        if let Some(value) = self.close_servers_on_exit {
            target.close_servers_on_exit = value;
        }
        if let Some(value) = self.close_servers_on_update {
            target.close_servers_on_update = value;
        }
        if let Some(value) = self.auto_accept_eula {
            target.auto_accept_eula = value;
        }
        if let Some(value) = &self.close_action {
            target.close_action.clone_from(value);
        }
        if let NullablePatch::Set(value) = self.auto_lightweight_minutes {
            target.auto_lightweight_minutes = value;
        }
        if let Some(value) = &self.proxy {
            target.proxy.clone_from(value);
        }
        if let Some(value) = self.download_connections {
            target.download_connections = value;
        }
        if let Some(value) = self.default_max_memory {
            target.default_max_memory = value;
        }
        if let Some(value) = self.default_min_memory {
            target.default_min_memory = value;
        }
        if let Some(value) = self.default_port {
            target.default_port = value;
        }
        if let Some(value) = &self.default_java_path {
            target.default_java_path.clone_from(value);
        }
        if let Some(value) = &self.default_jvm_args {
            target.default_jvm_args.clone_from(value);
        }
        if let Some(value) = &self.cached_java_list {
            target.cached_java_list.clone_from(value);
        }
        if let Some(value) = self.console_font_size {
            target.console_font_size = value;
        }
        if let Some(value) = &self.console_font_family {
            target.console_font_family.clone_from(value);
        }
        if let Some(value) = self.console_letter_spacing {
            target.console_letter_spacing = value;
        }
        if let Some(value) = self.max_log_lines {
            target.max_log_lines = value;
        }
        if let Some(value) = self.console_drop_empty_line {
            target.console_drop_empty_line = value;
        }
        if let Some(value) = self.automation_skip_keep {
            target.automation_skip_keep = value;
        }
        if let Some(value) = &self.background_image {
            target.background_image.clone_from(value);
        }
        if let Some(value) = self.background_opacity {
            target.background_opacity = value;
        }
        if let Some(value) = self.background_blur {
            target.background_blur = value;
        }
        if let Some(value) = self.background_brightness {
            target.background_brightness = value;
        }
        if let Some(value) = &self.background_size {
            target.background_size.clone_from(value);
        }
        if let Some(value) = self.acrylic_enabled {
            target.acrylic_enabled = value;
        }
        if let Some(value) = &self.acrylic_blur_level {
            target.acrylic_blur_level.clone_from(value);
        }
        if let Some(value) = &self.theme {
            target.theme.clone_from(value);
        }
        if let Some(value) = &self.color {
            target.color.clone_from(value);
        }
        if let Some(value) = self.font_size {
            target.font_size = value;
        }
        if let Some(value) = &self.font_family {
            target.font_family.clone_from(value);
        }
        if let Some(value) = self.minimal_mode {
            target.minimal_mode = value;
        }
        if let NullablePatch::Set(value) = self.window_width {
            target.window_width = value;
        }
        if let NullablePatch::Set(value) = self.window_height {
            target.window_height = value;
        }
        if let NullablePatch::Set(value) = self.window_x {
            target.window_x = value;
        }
        if let NullablePatch::Set(value) = self.window_y {
            target.window_y = value;
        }
        if let NullablePatch::Set(value) = self.window_maximized {
            target.window_maximized = value;
        }
        if let Some(value) = &self.language {
            target.language.clone_from(value);
        }
        if let NullablePatch::Set(value) = &self.locales_base_url {
            target.locales_base_url.clone_from(value);
        }
        if let Some(value) = self.developer_mode {
            target.developer_mode = value;
        }
        if let Some(value) = &self.last_run_path {
            target.last_run_path.clone_from(value);
        }
        if let Some(value) = self.agreed_to_terms {
            target.agreed_to_terms = value;
        }
        if let Some(value) = &self.tunnel_relay_url {
            target.tunnel_relay_url.clone_from(value);
        }
        if let Some(value) = self.tunnel_join_port {
            target.tunnel_join_port = value;
        }
        if let Some(value) = &self.tunnel_join_uri {
            target.tunnel_join_uri.clone_from(value);
        }
        if let Some(value) = &self.tunnel_host_link_lifetime {
            target.tunnel_host_link_lifetime.clone_from(value);
        }
        if let NullablePatch::Set(value) = self.tunnel_host_max_players {
            target.tunnel_host_max_players = value;
        }
        if let Some(value) = &self.plugin_allowed_commands {
            target.plugin_allowed_commands.clone_from(value);
        }
        if let Some(value) = &self.plugin_blocked_commands {
            target.plugin_blocked_commands.clone_from(value);
        }
    }

    /// 请求是否未指定任何可更新字段。
    pub fn is_empty(&self) -> bool {
        self.close_servers_on_exit.is_none()
            && self.close_servers_on_update.is_none()
            && self.auto_accept_eula.is_none()
            && self.close_action.is_none()
            && self.auto_lightweight_minutes.is_unchanged()
            && self.proxy.is_none()
            && self.download_connections.is_none()
            && self.default_max_memory.is_none()
            && self.default_min_memory.is_none()
            && self.default_port.is_none()
            && self.default_java_path.is_none()
            && self.default_jvm_args.is_none()
            && self.cached_java_list.is_none()
            && self.console_font_size.is_none()
            && self.console_font_family.is_none()
            && self.console_letter_spacing.is_none()
            && self.max_log_lines.is_none()
            && self.console_drop_empty_line.is_none()
            && self.automation_skip_keep.is_none()
            && self.background_image.is_none()
            && self.background_opacity.is_none()
            && self.background_blur.is_none()
            && self.background_brightness.is_none()
            && self.background_size.is_none()
            && self.acrylic_enabled.is_none()
            && self.acrylic_blur_level.is_none()
            && self.theme.is_none()
            && self.color.is_none()
            && self.font_size.is_none()
            && self.font_family.is_none()
            && self.minimal_mode.is_none()
            && self.window_width.is_unchanged()
            && self.window_height.is_unchanged()
            && self.window_x.is_unchanged()
            && self.window_y.is_unchanged()
            && self.window_maximized.is_unchanged()
            && self.language.is_none()
            && self.locales_base_url.is_unchanged()
            && self.developer_mode.is_none()
            && self.last_run_path.is_none()
            && self.agreed_to_terms.is_none()
            && self.tunnel_relay_url.is_none()
            && self.tunnel_join_port.is_none()
            && self.tunnel_join_uri.is_none()
            && self.tunnel_host_link_lifetime.is_none()
            && self.tunnel_host_max_players.is_unchanged()
            && self.plugin_allowed_commands.is_none()
            && self.plugin_blocked_commands.is_none()
    }
}

/// 设置更新结果，包含更新后的设置和变更分组。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateResult {
    pub settings: AppPreferences,
    pub changed_groups: Vec<SettingsGroup>,
}

/// 基础偏好更新结果，不包含实例注册表或文件版本。
pub type PreferencesUpdateResult = UpdateResult;

#[cfg(test)]
mod tests {
    use crate::proxy::{ProxyMode, ProxySettings};

    use super::{AppPreferences, NullablePatch, PartialAppPreferences, PartialAppSettings};
    use crate::settings::AppSettings;

    #[test]
    fn nullable_patch_distinguishes_missing_null_and_value() {
        let missing: PartialAppSettings =
            serde_json::from_str("{}").expect("empty partial settings should deserialize");
        assert_eq!(missing.window_x, NullablePatch::Unchanged);
        assert_eq!(missing.locales_base_url, NullablePatch::Unchanged);
        assert_eq!(missing.auto_lightweight_minutes, NullablePatch::Unchanged);

        let clear: PartialAppSettings = serde_json::from_str(
            r#"{"window_x":null,"locales_base_url":null,"auto_lightweight_minutes":null}"#,
        )
        .expect("nullable fields should accept null");
        assert_eq!(clear.window_x, NullablePatch::Set(None));
        assert_eq!(clear.locales_base_url, NullablePatch::Set(None));
        assert_eq!(clear.auto_lightweight_minutes, NullablePatch::Set(None));

        let set: PartialAppSettings = serde_json::from_str(
            r#"{"window_x":120,"locales_base_url":"https://example.invalid/locales","auto_lightweight_minutes":3}"#,
        )
        .expect("nullable fields should accept values");
        assert_eq!(set.window_x, NullablePatch::Set(Some(120)));
        assert_eq!(
            set.locales_base_url,
            NullablePatch::Set(Some("https://example.invalid/locales".to_string()))
        );
        assert_eq!(set.auto_lightweight_minutes, NullablePatch::Set(Some(3)));
    }

    #[test]
    fn nullable_patch_can_clear_existing_values() {
        let mut settings = AppPreferences::from_settings(&AppSettings {
            window_x: Some(120),
            locales_base_url: Some("https://example.invalid/locales".to_string()),
            auto_lightweight_minutes: Some(3),
            ..AppSettings::default()
        });
        let partial: PartialAppSettings = serde_json::from_str(
            r#"{"window_x":null,"locales_base_url":null,"auto_lightweight_minutes":null}"#,
        )
        .expect("nullable fields should accept null");

        partial.merge_into(&mut settings);

        assert_eq!(settings.window_x, None);
        assert_eq!(settings.locales_base_url, None);
        assert_eq!(settings.auto_lightweight_minutes, None);
    }

    #[test]
    fn unchanged_nullable_fields_are_omitted_when_serialized() {
        let value = serde_json::to_value(PartialAppSettings::default())
            .expect("partial settings should serialize");

        assert!(value.get("window_x").is_none());
        assert!(value.get("locales_base_url").is_none());
        assert!(value.get("auto_lightweight_minutes").is_none());
    }

    #[test]
    fn download_connections_only_patch_is_not_empty_and_merges() {
        use crate::download::DownloadConnectionLimits;
        use crate::settings::SettingsGroup;

        let partial: PartialAppPreferences = serde_json::from_str(
            r#"{"download_connections":{"total":64,"per_task":4,"per_server":8}}"#,
        )
        .expect("download connection patch should deserialize");
        assert!(!partial.is_empty());

        let mut settings = AppPreferences::default();
        partial.merge_into(&mut settings);

        assert_eq!(
            settings.download_connections,
            DownloadConnectionLimits { total: 64, per_task: 4, per_server: 8 }
        );
        assert!(settings.validate().is_ok());
        assert_eq!(
            settings.changed_groups(&AppPreferences::default()),
            vec![SettingsGroup::Network]
        );
    }

    #[test]
    fn partial_settings_can_replace_proxy_strategy() {
        let mut settings = AppPreferences::default();
        let partial = PartialAppPreferences {
            proxy: Some(ProxySettings {
                mode: ProxyMode::Manual {
                    proxy_url: "http://127.0.0.1:7890".into(),
                },
            }),
            ..PartialAppPreferences::default()
        };

        partial.merge_into(&mut settings);

        assert_eq!(
            settings.proxy,
            ProxySettings {
                mode: ProxyMode::Manual {
                    proxy_url: "http://127.0.0.1:7890".into()
                }
            }
        );
    }
}
