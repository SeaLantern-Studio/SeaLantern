//! 基础应用偏好视图。
//!
//! 该类型与 `AppSettings` 共用磁盘字段，但刻意不包含 `registry` 与
//! `config_version`，用于偏好服务和前端契约，阻止普通设置请求覆盖实例登记。

use serde::{Deserialize, Serialize};

use super::{AppSettings, SettingsGroup, SettingsValidationError};

/// 可由基础设置界面读取和更新的偏好。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppPreferences {
    pub close_servers_on_exit: bool,
    pub close_servers_on_update: bool,
    pub auto_accept_eula: bool,
    pub close_action: String,
    pub auto_lightweight_minutes: Option<u32>,
    pub proxy: crate::proxy::ProxySettings,
    pub download_connections: crate::download::DownloadConnectionLimits,
    pub default_max_memory: u32,
    pub default_min_memory: u32,
    pub default_port: u16,
    pub default_java_path: String,
    pub default_jvm_args: String,
    pub cached_java_list: Vec<crate::java::JavaInfo>,
    pub console_font_size: u32,
    pub console_font_family: String,
    pub console_letter_spacing: i32,
    pub max_log_lines: u32,
    pub console_drop_empty_line: bool,
    /// 每个自动任务最多保留几条未执行记录。
    pub automation_skip_keep: u32,
    pub background_image: String,
    pub background_opacity: f32,
    pub background_blur: u32,
    pub background_brightness: f32,
    pub background_size: String,
    pub acrylic_enabled: bool,
    pub acrylic_blur_level: String,
    pub theme: String,
    pub color: String,
    pub font_size: u32,
    pub font_family: String,
    pub minimal_mode: bool,
    pub window_width: Option<u32>,
    pub window_height: Option<u32>,
    pub window_x: Option<i32>,
    pub window_y: Option<i32>,
    pub window_maximized: Option<bool>,
    pub language: String,
    pub locales_base_url: Option<String>,
    pub developer_mode: bool,
    pub last_run_path: String,
    pub agreed_to_terms: bool,
    pub tunnel_relay_url: String,
    pub tunnel_join_port: u16,
    pub tunnel_join_uri: String,
    pub tunnel_host_link_lifetime: String,
    pub tunnel_host_max_players: Option<u32>,
    pub plugin_allowed_commands: Vec<String>,
    pub plugin_blocked_commands: Vec<String>,
}

impl Default for AppPreferences {
    fn default() -> Self {
        Self {
            close_servers_on_exit: true,
            close_servers_on_update: true,
            auto_accept_eula: true,
            close_action: "ask".into(),
            auto_lightweight_minutes: None,
            proxy: crate::proxy::ProxySettings::default(),
            download_connections: crate::download::DownloadConnectionLimits::default(),
            default_max_memory: 2048,
            default_min_memory: 512,
            default_port: 25565,
            default_java_path: String::new(),
            default_jvm_args: String::new(),
            cached_java_list: Vec::new(),
            console_font_size: 13,
            console_font_family: String::new(),
            console_letter_spacing: 0,
            max_log_lines: 5000,
            console_drop_empty_line: true,
            automation_skip_keep: 500,
            background_image: String::new(),
            background_opacity: 0.3,
            background_blur: 0,
            background_brightness: 1.0,
            background_size: "cover".into(),
            acrylic_enabled: false,
            acrylic_blur_level: super::app::DEFAULT_ACRYLIC_BLUR_LEVEL.to_string(),
            theme: "auto".into(),
            color: "default".into(),
            font_size: 14,
            font_family: String::new(),
            minimal_mode: false,
            window_width: Some(1200),
            window_height: Some(720),
            window_x: None,
            window_y: None,
            window_maximized: Some(false),
            language: "zh-CN".into(),
            locales_base_url: None,
            developer_mode: false,
            last_run_path: String::new(),
            agreed_to_terms: false,
            tunnel_relay_url: String::new(),
            tunnel_join_port: super::app::DEFAULT_TUNNEL_JOIN_PORT,
            tunnel_join_uri: String::new(),
            tunnel_host_link_lifetime: super::app::DEFAULT_TUNNEL_LINK_LIFETIME.to_string(),
            tunnel_host_max_players: None,
            plugin_allowed_commands: Vec::new(),
            plugin_blocked_commands: Vec::new(),
        }
    }
}

impl AppPreferences {
    /// 从持久化设置中提取偏好字段。
    pub fn from_settings(settings: &AppSettings) -> Self {
        Self {
            close_servers_on_exit: settings.close_servers_on_exit,
            close_servers_on_update: settings.close_servers_on_update,
            auto_accept_eula: settings.auto_accept_eula,
            close_action: settings.close_action.clone(),
            auto_lightweight_minutes: settings.auto_lightweight_minutes,
            proxy: settings.proxy.clone(),
            download_connections: settings.download_connections,
            default_max_memory: settings.default_max_memory,
            default_min_memory: settings.default_min_memory,
            default_port: settings.default_port,
            default_java_path: settings.default_java_path.clone(),
            default_jvm_args: settings.default_jvm_args.clone(),
            cached_java_list: settings.cached_java_list.clone(),
            console_font_size: settings.console_font_size,
            console_font_family: settings.console_font_family.clone(),
            console_letter_spacing: settings.console_letter_spacing,
            max_log_lines: settings.max_log_lines,
            console_drop_empty_line: settings.console_drop_empty_line,
            automation_skip_keep: settings.automation_skip_keep,
            background_image: settings.background_image.clone(),
            background_opacity: settings.background_opacity,
            background_blur: settings.background_blur,
            background_brightness: settings.background_brightness,
            background_size: settings.background_size.clone(),
            acrylic_enabled: settings.acrylic_enabled,
            acrylic_blur_level: settings.acrylic_blur_level.clone(),
            theme: settings.theme.clone(),
            color: settings.color.clone(),
            font_size: settings.font_size,
            font_family: settings.font_family.clone(),
            minimal_mode: settings.minimal_mode,
            window_width: settings.window_width,
            window_height: settings.window_height,
            window_x: settings.window_x,
            window_y: settings.window_y,
            window_maximized: settings.window_maximized,
            language: settings.language.clone(),
            locales_base_url: settings.locales_base_url.clone(),
            developer_mode: settings.developer_mode,
            last_run_path: settings.last_run_path.clone(),
            agreed_to_terms: settings.agreed_to_terms,
            tunnel_relay_url: settings.tunnel_relay_url.clone(),
            tunnel_join_port: settings.tunnel_join_port,
            tunnel_join_uri: settings.tunnel_join_uri.clone(),
            tunnel_host_link_lifetime: settings.tunnel_host_link_lifetime.clone(),
            tunnel_host_max_players: settings.tunnel_host_max_players,
            plugin_allowed_commands: settings.plugin_allowed_commands.clone(),
            plugin_blocked_commands: settings.plugin_blocked_commands.clone(),
        }
    }

    /// 把偏好应用到持久化模型，不触碰版本号或实例注册表。
    pub fn apply_to(&self, settings: &mut AppSettings) {
        settings.close_servers_on_exit = self.close_servers_on_exit;
        settings.close_servers_on_update = self.close_servers_on_update;
        settings.auto_accept_eula = self.auto_accept_eula;
        settings.close_action.clone_from(&self.close_action);
        settings.auto_lightweight_minutes = self.auto_lightweight_minutes;
        settings.proxy.clone_from(&self.proxy);
        settings.download_connections = self.download_connections;
        settings.default_max_memory = self.default_max_memory;
        settings.default_min_memory = self.default_min_memory;
        settings.default_port = self.default_port;
        settings
            .default_java_path
            .clone_from(&self.default_java_path);
        settings.default_jvm_args.clone_from(&self.default_jvm_args);
        settings.cached_java_list.clone_from(&self.cached_java_list);
        settings.console_font_size = self.console_font_size;
        settings
            .console_font_family
            .clone_from(&self.console_font_family);
        settings.console_letter_spacing = self.console_letter_spacing;
        settings.max_log_lines = self.max_log_lines;
        settings.console_drop_empty_line = self.console_drop_empty_line;
        settings.automation_skip_keep = self.automation_skip_keep;
        settings.background_image.clone_from(&self.background_image);
        settings.background_opacity = self.background_opacity;
        settings.background_blur = self.background_blur;
        settings.background_brightness = self.background_brightness;
        settings.background_size.clone_from(&self.background_size);
        settings.acrylic_enabled = self.acrylic_enabled;
        settings
            .acrylic_blur_level
            .clone_from(&self.acrylic_blur_level);
        settings.theme.clone_from(&self.theme);
        settings.color.clone_from(&self.color);
        settings.font_size = self.font_size;
        settings.font_family.clone_from(&self.font_family);
        settings.minimal_mode = self.minimal_mode;
        settings.window_width = self.window_width;
        settings.window_height = self.window_height;
        settings.window_x = self.window_x;
        settings.window_y = self.window_y;
        settings.window_maximized = self.window_maximized;
        settings.language.clone_from(&self.language);
        settings.locales_base_url.clone_from(&self.locales_base_url);
        settings.developer_mode = self.developer_mode;
        settings.last_run_path.clone_from(&self.last_run_path);
        settings.agreed_to_terms = self.agreed_to_terms;
        settings.tunnel_relay_url.clone_from(&self.tunnel_relay_url);
        settings.tunnel_join_port = self.tunnel_join_port;
        settings.tunnel_join_uri.clone_from(&self.tunnel_join_uri);
        settings
            .tunnel_host_link_lifetime
            .clone_from(&self.tunnel_host_link_lifetime);
        settings.tunnel_host_max_players = self.tunnel_host_max_players;
        settings
            .plugin_allowed_commands
            .clone_from(&self.plugin_allowed_commands);
        settings
            .plugin_blocked_commands
            .clone_from(&self.plugin_blocked_commands);
    }

    /// 校验基础偏好，不包含本机实例注册表。
    pub fn validate(&self) -> Result<(), SettingsValidationError> {
        let mut settings = AppSettings::default();
        self.apply_to(&mut settings);
        settings.validate_preferences()
    }

    /// 返回偏好字段发生变化的分组。
    pub fn changed_groups(&self, other: &Self) -> Vec<SettingsGroup> {
        let mut current = AppSettings::default();
        let mut next = AppSettings::default();
        self.apply_to(&mut current);
        other.apply_to(&mut next);
        current.changed_groups(&next)
    }

    /// 是否含至少一个可导入字段。
    pub fn is_default(&self) -> bool {
        self == &Self::default()
    }
}
