//! 应用设置模型与变更分组。

use serde::{Deserialize, Serialize};

use crate::download::DownloadConnectionLimits;
use crate::java::JavaInfo;
use crate::proxy::{ProxyConfigError, ProxySettings};

use super::registry::InstanceRegistrySection;

/// 当前配置版本号。
///
/// 由配置管理器据此做版本门禁：文件版本更高 → 拒绝加载（老程序别读坏新
/// 文件）；更低 → 锁内备份并按版本号分步升级。递增条件为「旧数据无法被
/// `serde` 默认值安全吸收」的变更（字段语义改变、需搬移或丢弃旧值）；纯
/// 新增的 `#[serde(default)]` 字段不构成递增理由——旧文件反序列化时自动
/// 补默认值。
///
/// v7：`AppSettings.registry`（实例注册表分区）引入；缺该字段的旧文件经
/// 默认值兼容，无字段搬移步骤。
pub const CURRENT_CONFIG_VERSION: u32 = 7;

/// 亚克力模糊级别的默认值，旧配置缺字段时回落到这里。
pub const DEFAULT_ACRYLIC_BLUR_LEVEL: &str = "medium";

/// 联机页加入方本地端口的默认值。
pub const DEFAULT_TUNNEL_JOIN_PORT: u16 = 30000;

/// 联机页分享链接有效期的默认值。
pub const DEFAULT_TUNNEL_LINK_LIFETIME: &str = "always";

/// 联机分享链接有效期支持的取值，与前端下拉框一一对应。
pub const TUNNEL_LINK_LIFETIMES: [&str; 7] = ["always", "never", "1h", "3h", "6h", "12h", "24h"];

/// 下载连接数设置在校验错误里的字段名。
pub const DOWNLOAD_CONNECTIONS_FIELD: &str = "download_connections";

/// 完整设置不符合业务约束。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingsValidationError {
    field: &'static str,
    message: &'static str,
}

impl SettingsValidationError {
    pub(crate) fn new(field: &'static str, message: &'static str) -> Self {
        Self { field, message }
    }

    /// 返回违反约束的设置字段。
    pub fn field(self) -> &'static str {
        self.field
    }

    /// 返回不包含用户数据的稳定校验原因。
    pub fn message(self) -> &'static str {
        self.message
    }
}

impl std::fmt::Display for SettingsValidationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "invalid setting '{}': {}", self.field, self.message)
    }
}

impl std::error::Error for SettingsValidationError {}

/// 控制台日志的显示方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsoleLogStyle {
    /// 时间、级别、来源显示成标签。
    #[default]
    Tags,
    /// 原始日志，行首的时间、级别、来源上色。
    Colored,
    /// 原始日志。
    Raw,
}

/// 设置变更分组，用于调用方按组刷新状态。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SettingsGroup {
    General,
    Network,
    ServerDefaults,
    Console,
    Appearance,
    Window,
    Developer,
    Tunnel,
    PluginCommands,
    /// 实例注册表：主资源目录、附加服务器目录、信任与忽略名单。
    Registry,
    /// 自动任务。
    Automation,
}

/// 完整的应用设置。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub config_version: u32,

    pub close_servers_on_exit: bool,
    pub close_servers_on_update: bool,
    pub auto_accept_eula: bool,
    pub close_action: String,
    pub auto_lightweight_minutes: Option<u32>,

    /// 全局出站网络代理策略。
    pub proxy: ProxySettings,
    /// 下载连接数上限（总连接数、单任务、单服务器）。
    pub download_connections: DownloadConnectionLimits,

    pub default_max_memory: u32,
    pub default_min_memory: u32,
    pub default_port: u16,
    pub default_java_path: String,
    pub default_jvm_args: String,
    pub cached_java_list: Vec<JavaInfo>,

    pub console_font_size: u32,
    pub console_font_family: String,
    pub console_letter_spacing: i32,
    pub max_log_lines: u32,
    pub console_drop_empty_line: bool,
    pub console_log_style: ConsoleLogStyle,
    /// 控制台每行日志左边显示它在日志库里的编号。
    pub console_show_line_number: bool,
    /// 控制台资源占用的告警线：整台电脑的占用超过这个百分比就标红。
    pub resource_alert_cpu: u32,
    pub resource_alert_memory: u32,
    pub resource_alert_disk: u32,

    /// 每个自动任务最多保留几条未执行记录，超出删最旧的。范围见 [`AUTOMATION_SKIP_KEEP_MAX`]。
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

    /// 联机页：自定义 Relay 地址；为空表示使用默认中继。
    pub tunnel_relay_url: String,
    /// 联机页：加入方使用的本地监听端口。
    pub tunnel_join_port: u16,
    /// 联机页：上次成功加入所使用的邀请链接。
    pub tunnel_join_uri: String,
    /// 联机页：房主分享链接的有效期策略。
    pub tunnel_host_link_lifetime: String,
    /// 联机页：房主允许的最大玩家数；为空表示不限制。
    pub tunnel_host_max_players: Option<u32>,

    pub plugin_allowed_commands: Vec<String>,
    pub plugin_blocked_commands: Vec<String>,

    /// 实例注册表：主资源目录、附加服务器目录与信任状态。
    pub registry: InstanceRegistrySection,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            config_version: CURRENT_CONFIG_VERSION,
            close_servers_on_exit: true,
            close_servers_on_update: true,
            auto_accept_eula: true,
            close_action: "ask".into(),
            auto_lightweight_minutes: None,
            proxy: ProxySettings::default(),
            download_connections: DownloadConnectionLimits::default(),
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
            automation_skip_keep: 500,
            console_drop_empty_line: true,
            console_log_style: ConsoleLogStyle::default(),
            console_show_line_number: false,
            resource_alert_cpu: 80,
            resource_alert_memory: 95,
            resource_alert_disk: 90,
            background_image: String::new(),
            background_opacity: 0.3,
            background_blur: 0,
            background_brightness: 1.0,
            background_size: "cover".into(),
            acrylic_enabled: false,
            acrylic_blur_level: DEFAULT_ACRYLIC_BLUR_LEVEL.to_string(),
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
            tunnel_join_port: DEFAULT_TUNNEL_JOIN_PORT,
            tunnel_join_uri: String::new(),
            tunnel_host_link_lifetime: DEFAULT_TUNNEL_LINK_LIFETIME.to_string(),
            tunnel_host_max_players: None,
            plugin_allowed_commands: vec![],
            plugin_blocked_commands: vec![],
            registry: InstanceRegistrySection::default(),
        }
    }
}

/// 一个数字设置项的取值范围（两端都含）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct NumberLimit {
    pub min: u64,
    pub max: u64,
}

impl NumberLimit {
    fn contains(self, value: u64) -> bool {
        (self.min..=self.max).contains(&value)
    }
}

/// 设置页里直接输入数字的几项的取值范围。后端保存时按它检查，设置页按它在输入框下提示
/// （范围只写这一份）。不是范围的规则（最小内存不能大于最大内存等）只在保存时检查。
pub const NUMBER_LIMITS: &[(&str, NumberLimit)] = &[
    ("default_max_memory", NumberLimit { min: 1, max: u32::MAX as u64 }),
    ("default_min_memory", NumberLimit { min: 1, max: u32::MAX as u64 }),
    ("default_port", NumberLimit { min: 1, max: u16::MAX as u64 }),
    (
        "automation_skip_keep",
        NumberLimit {
            min: 1,
            max: AUTOMATION_SKIP_KEEP_MAX as u64,
        },
    ),
    ("resource_alert_cpu", PERCENT),
    ("resource_alert_memory", PERCENT),
    ("resource_alert_disk", PERCENT),
];

const PERCENT: NumberLimit = NumberLimit { min: 1, max: 100 };

/// [`NUMBER_LIMITS`] 里某一项的范围。
pub fn number_limit(field: &str) -> Option<NumberLimit> {
    NUMBER_LIMITS
        .iter()
        .find(|(name, _)| *name == field)
        .map(|(_, limit)| *limit)
}

/// 每个自动任务最多保留的未执行记录条数上限（下限是 1）。
pub const AUTOMATION_SKIP_KEEP_MAX: u32 = 100_000;

impl AppSettings {
    /// 校验写入配置文件前必须满足的业务不变量。
    pub fn validate(&self) -> Result<(), SettingsValidationError> {
        // 设置页直接输入数字的几项：范围和设置页提示用的是同一份（NUMBER_LIMITS）
        for (field, value) in [
            ("default_max_memory", u64::from(self.default_max_memory)),
            ("default_min_memory", u64::from(self.default_min_memory)),
            ("default_port", u64::from(self.default_port)),
            ("automation_skip_keep", u64::from(self.automation_skip_keep)),
            ("resource_alert_cpu", u64::from(self.resource_alert_cpu)),
            ("resource_alert_memory", u64::from(self.resource_alert_memory)),
            ("resource_alert_disk", u64::from(self.resource_alert_disk)),
        ] {
            if let Some(limit) = number_limit(field)
                && !limit.contains(value)
            {
                return Err(SettingsValidationError::new(field, "out of range"));
            }
        }
        if self.default_min_memory > self.default_max_memory {
            return Err(SettingsValidationError::new(
                "default_min_memory",
                "must not exceed default_max_memory",
            ));
        }
        if self
            .auto_lightweight_minutes
            .is_some_and(|minutes| !(1..=1440).contains(&minutes))
        {
            return Err(SettingsValidationError::new(
                "auto_lightweight_minutes",
                "must be between 1 and 1440 when set",
            ));
        }
        self.proxy.validate().map_err(|error| {
            SettingsValidationError::new(
                "proxy",
                match error {
                    ProxyConfigError::EmptyManualProxy => "manual proxy URL must not be empty",
                },
            )
        })?;
        self.download_connections.validate().map_err(|error| {
            SettingsValidationError::new(DOWNLOAD_CONNECTIONS_FIELD, error.message())
        })?;
        validate_unit_interval("background_opacity", self.background_opacity)?;
        validate_unit_interval("background_brightness", self.background_brightness)?;
        if self.window_width == Some(0) {
            return Err(SettingsValidationError::new(
                "window_width",
                "must be greater than zero when set",
            ));
        }
        if self.window_height == Some(0) {
            return Err(SettingsValidationError::new(
                "window_height",
                "must be greater than zero when set",
            ));
        }
        if self.tunnel_join_port == 0 {
            return Err(SettingsValidationError::new(
                "tunnel_join_port",
                "must be greater than zero",
            ));
        }
        if !TUNNEL_LINK_LIFETIMES.contains(&self.tunnel_host_link_lifetime.as_str()) {
            return Err(SettingsValidationError::new(
                "tunnel_host_link_lifetime",
                "must be one of always, never, 1h, 3h, 6h, 12h, 24h",
            ));
        }
        if self.tunnel_host_max_players == Some(0) {
            return Err(SettingsValidationError::new(
                "tunnel_host_max_players",
                "must be greater than zero when set",
            ));
        }
        // 注册表分区自带校验（空路径/空信任 id/重复条目）；嵌套字段名保持
        // 原样上报，调用方按需再映射。
        self.registry.validate()?;
        Ok(())
    }

    /// 返回与 `other` 相比发生变更的分组列表。
    pub fn changed_groups(&self, other: &Self) -> Vec<SettingsGroup> {
        let mut groups = Vec::new();

        if self.close_servers_on_exit != other.close_servers_on_exit
            || self.close_servers_on_update != other.close_servers_on_update
            || self.auto_accept_eula != other.auto_accept_eula
            || self.close_action != other.close_action
            || self.auto_lightweight_minutes != other.auto_lightweight_minutes
        {
            groups.push(SettingsGroup::General);
        }

        if self.proxy != other.proxy || self.download_connections != other.download_connections {
            groups.push(SettingsGroup::Network);
        }

        if self.default_max_memory != other.default_max_memory
            || self.default_min_memory != other.default_min_memory
            || self.default_port != other.default_port
            || self.default_java_path != other.default_java_path
            || self.default_jvm_args != other.default_jvm_args
            || self.cached_java_list != other.cached_java_list
        {
            groups.push(SettingsGroup::ServerDefaults);
        }

        if self.console_font_size != other.console_font_size
            || self.console_font_family != other.console_font_family
            || self.console_letter_spacing != other.console_letter_spacing
            || self.max_log_lines != other.max_log_lines
            || self.console_drop_empty_line != other.console_drop_empty_line
            || self.console_log_style != other.console_log_style
            || self.console_show_line_number != other.console_show_line_number
            || self.resource_alert_cpu != other.resource_alert_cpu
            || self.resource_alert_memory != other.resource_alert_memory
            || self.resource_alert_disk != other.resource_alert_disk
        {
            groups.push(SettingsGroup::Console);
        }

        if self.automation_skip_keep != other.automation_skip_keep {
            groups.push(SettingsGroup::Automation);
        }

        if self.background_image != other.background_image
            || self.background_opacity != other.background_opacity
            || self.background_blur != other.background_blur
            || self.background_brightness != other.background_brightness
            || self.background_size != other.background_size
            || self.acrylic_enabled != other.acrylic_enabled
            || self.acrylic_blur_level != other.acrylic_blur_level
            || self.theme != other.theme
            || self.color != other.color
            || self.font_size != other.font_size
            || self.font_family != other.font_family
            || self.minimal_mode != other.minimal_mode
        {
            groups.push(SettingsGroup::Appearance);
        }

        if self.window_width != other.window_width
            || self.window_height != other.window_height
            || self.window_x != other.window_x
            || self.window_y != other.window_y
            || self.window_maximized != other.window_maximized
        {
            groups.push(SettingsGroup::Window);
        }

        if self.language != other.language
            || self.locales_base_url != other.locales_base_url
            || self.developer_mode != other.developer_mode
            || self.last_run_path != other.last_run_path
            || self.agreed_to_terms != other.agreed_to_terms
        {
            groups.push(SettingsGroup::Developer);
        }

        if self.plugin_allowed_commands != other.plugin_allowed_commands
            || self.plugin_blocked_commands != other.plugin_blocked_commands
        {
            groups.push(SettingsGroup::PluginCommands);
        }

        if self.tunnel_relay_url != other.tunnel_relay_url
            || self.tunnel_join_port != other.tunnel_join_port
            || self.tunnel_join_uri != other.tunnel_join_uri
            || self.tunnel_host_link_lifetime != other.tunnel_host_link_lifetime
            || self.tunnel_host_max_players != other.tunnel_host_max_players
        {
            groups.push(SettingsGroup::Tunnel);
        }

        if self.registry != other.registry {
            groups.push(SettingsGroup::Registry);
        }

        groups
    }
}

fn validate_unit_interval(field: &'static str, value: f32) -> Result<(), SettingsValidationError> {
    if value.is_finite() && (0.0..=1.0).contains(&value) {
        Ok(())
    } else {
        Err(SettingsValidationError::new(
            field,
            "must be a finite value between zero and one",
        ))
    }
}

#[cfg(test)]
mod tests {
    use crate::proxy::{ProxyMode, ProxySettings};

    use super::{
        AUTOMATION_SKIP_KEEP_MAX, AppSettings, ConsoleLogStyle, DEFAULT_ACRYLIC_BLUR_LEVEL,
        DEFAULT_TUNNEL_JOIN_PORT, DEFAULT_TUNNEL_LINK_LIFETIME, InstanceRegistrySection,
        NUMBER_LIMITS, SettingsGroup,
    };

    #[test]
    fn legacy_settings_default_to_medium_acrylic_blur() {
        let settings: AppSettings =
            serde_json::from_str("{}").expect("legacy settings should load");

        assert_eq!(settings.acrylic_blur_level, DEFAULT_ACRYLIC_BLUR_LEVEL);
    }

    #[test]
    fn legacy_settings_default_tunnel_preferences() {
        let settings: AppSettings =
            serde_json::from_str("{}").expect("legacy settings should load");

        assert_eq!(settings.tunnel_join_port, DEFAULT_TUNNEL_JOIN_PORT);
        assert_eq!(settings.tunnel_host_link_lifetime, DEFAULT_TUNNEL_LINK_LIFETIME);
        assert_eq!(settings.tunnel_host_max_players, None);
        assert!(settings.tunnel_relay_url.is_empty());
        assert!(settings.tunnel_join_uri.is_empty());
    }

    #[test]
    fn tunnel_change_marks_tunnel_group() {
        let current = AppSettings::default();
        let changed = AppSettings {
            tunnel_join_port: 25566,
            ..current.clone()
        };

        assert_eq!(current.changed_groups(&changed), vec![SettingsGroup::Tunnel]);
    }

    #[test]
    fn validation_rejects_unknown_tunnel_link_lifetime() {
        let settings = AppSettings {
            tunnel_host_link_lifetime: "2h".into(),
            ..AppSettings::default()
        };

        assert_eq!(
            settings
                .validate()
                .expect_err("unknown link lifetime should fail")
                .field(),
            "tunnel_host_link_lifetime"
        );
    }

    #[test]
    fn number_limits_are_what_validation_checks() {
        // 设置页提示用的范围和保存时的检查是同一份：每一项的两端都通过，再往外一点都不通过
        let with = |field: &str, value: u64| {
            let mut settings = AppSettings::default();
            match field {
                "default_max_memory" => {
                    settings.default_max_memory = value as u32;
                    settings.default_min_memory = 1;
                }
                "default_min_memory" => {
                    settings.default_min_memory = value as u32;
                    settings.default_max_memory = u32::MAX;
                }
                "default_port" => settings.default_port = value as u16,
                "automation_skip_keep" => settings.automation_skip_keep = value as u32,
                "resource_alert_cpu" => settings.resource_alert_cpu = value as u32,
                "resource_alert_memory" => settings.resource_alert_memory = value as u32,
                "resource_alert_disk" => settings.resource_alert_disk = value as u32,
                other => panic!("{other}"),
            }
            settings
        };
        for (field, limit) in NUMBER_LIMITS {
            assert!(with(field, limit.min).validate().is_ok(), "{field} min");
            assert!(with(field, limit.max).validate().is_ok(), "{field} max");
            let below = with(field, limit.min - 1).validate().unwrap_err();
            assert_eq!(below.field(), *field, "{field}");
        }
        let too_many = AppSettings {
            automation_skip_keep: AUTOMATION_SKIP_KEEP_MAX + 1,
            ..AppSettings::default()
        };
        assert_eq!(too_many.validate().unwrap_err().field(), "automation_skip_keep");
    }

    #[test]
    fn validation_rejects_automation_skip_keep_out_of_range() {
        for (value, ok) in
            [(0, false), (1, true), (AUTOMATION_SKIP_KEEP_MAX, true), (100_001, false)]
        {
            let settings = AppSettings {
                automation_skip_keep: value,
                ..AppSettings::default()
            };
            assert_eq!(settings.validate().is_ok(), ok, "{value}");
        }
    }

    #[test]
    fn legacy_settings_disable_auto_lightweight_mode() {
        let settings: AppSettings =
            serde_json::from_str("{}").expect("legacy settings should load");

        assert_eq!(settings.auto_lightweight_minutes, None);
    }

    #[test]
    fn auto_lightweight_change_marks_general_group() {
        let current = AppSettings::default();
        let changed = AppSettings {
            auto_lightweight_minutes: Some(3),
            ..current.clone()
        };

        assert_eq!(current.changed_groups(&changed), vec![SettingsGroup::General]);
    }

    #[test]
    fn console_log_style_defaults_to_tags_and_marks_console_group() {
        let current: AppSettings = serde_json::from_str("{}").expect("legacy settings should load");
        assert_eq!(current.console_log_style, ConsoleLogStyle::Tags);

        let mut changed = current.clone();
        changed.console_log_style = ConsoleLogStyle::Colored;
        assert_eq!(current.changed_groups(&changed), vec![SettingsGroup::Console]);
    }

    #[test]
    fn console_line_number_defaults_to_hidden_and_marks_console_group() {
        let current: AppSettings = serde_json::from_str("{}").expect("legacy settings should load");
        assert!(!current.console_show_line_number);

        let mut changed = current.clone();
        changed.console_show_line_number = true;
        assert_eq!(current.changed_groups(&changed), vec![SettingsGroup::Console]);
    }

    #[test]
    fn resource_alert_lines_stay_within_a_percentage_and_mark_console_group() {
        let current: AppSettings = serde_json::from_str("{}").expect("legacy settings should load");
        assert!(current.validate().is_ok());

        let mut changed = current.clone();
        changed.resource_alert_disk = 50;
        assert_eq!(current.changed_groups(&changed), vec![SettingsGroup::Console]);
        changed.resource_alert_disk = 101;
        assert_eq!(changed.validate().unwrap_err().field(), "resource_alert_disk");
    }

    #[test]
    fn acrylic_blur_change_marks_appearance_group() {
        let current = AppSettings::default();
        let mut changed = current.clone();
        changed.acrylic_blur_level = "high".into();

        assert_eq!(current.changed_groups(&changed), vec![SettingsGroup::Appearance]);
    }

    #[test]
    fn legacy_settings_default_to_adaptive_proxy() {
        let settings: AppSettings =
            serde_json::from_str("{}").expect("legacy settings should load with defaults");

        assert_eq!(settings.proxy, ProxySettings::default());
    }

    #[test]
    fn proxy_settings_use_stable_app_json_shape() {
        let settings = AppSettings {
            proxy: ProxySettings {
                mode: ProxyMode::Manual {
                    proxy_url: "http://127.0.0.1:7890".into(),
                },
            },
            ..AppSettings::default()
        };

        let value = serde_json::to_value(&settings).expect("app settings should serialize");

        assert_eq!(value["proxy"]["mode"], "manual");
        assert_eq!(value["proxy"]["proxy_url"], "http://127.0.0.1:7890");
    }

    #[test]
    fn proxy_change_marks_network_group() {
        let current = AppSettings::default();
        let changed = AppSettings {
            proxy: ProxySettings { mode: ProxyMode::Disabled },
            ..current.clone()
        };

        assert_eq!(current.changed_groups(&changed), vec![SettingsGroup::Network]);
    }

    #[test]
    fn validation_rejects_empty_manual_proxy() {
        let settings = AppSettings {
            proxy: ProxySettings {
                mode: ProxyMode::Manual { proxy_url: "  ".into() },
            },
            ..AppSettings::default()
        };

        assert_eq!(
            settings
                .validate()
                .expect_err("empty manual proxy should fail")
                .field(),
            "proxy"
        );
    }

    #[test]
    fn default_settings_satisfy_validation_rules() {
        AppSettings::default()
            .validate()
            .expect("default settings should always remain valid");
    }

    #[test]
    fn validation_rejects_invalid_memory_and_port_values() {
        let settings = AppSettings {
            default_min_memory: 0,
            ..AppSettings::default()
        };
        assert_eq!(
            settings
                .validate()
                .expect_err("zero minimum memory should fail")
                .field(),
            "default_min_memory"
        );

        let settings = AppSettings {
            default_max_memory: 0,
            ..AppSettings::default()
        };
        assert_eq!(
            settings
                .validate()
                .expect_err("zero maximum memory should fail")
                .field(),
            "default_max_memory"
        );

        let settings = AppSettings {
            default_min_memory: AppSettings::default().default_max_memory + 1,
            ..AppSettings::default()
        };
        assert_eq!(
            settings
                .validate()
                .expect_err("minimum memory above maximum should fail")
                .field(),
            "default_min_memory"
        );

        let settings = AppSettings {
            default_port: 0,
            ..AppSettings::default()
        };
        assert_eq!(
            settings
                .validate()
                .expect_err("zero port should fail")
                .field(),
            "default_port"
        );
    }

    #[test]
    fn validation_rejects_invalid_auto_lightweight_delay() {
        for invalid in [0, 1441] {
            let settings = AppSettings {
                auto_lightweight_minutes: Some(invalid),
                ..AppSettings::default()
            };
            assert_eq!(
                settings
                    .validate()
                    .expect_err("invalid auto lightweight delay should fail")
                    .field(),
                "auto_lightweight_minutes"
            );
        }
    }

    #[test]
    fn validation_rejects_invalid_visual_numeric_values() {
        for invalid in [-0.1, 1.1, f32::NAN, f32::INFINITY] {
            let settings = AppSettings {
                background_opacity: invalid,
                ..AppSettings::default()
            };
            assert_eq!(
                settings
                    .validate()
                    .expect_err("invalid opacity should fail")
                    .field(),
                "background_opacity"
            );
        }

        let settings = AppSettings {
            background_brightness: f32::NEG_INFINITY,
            ..AppSettings::default()
        };
        assert_eq!(
            settings
                .validate()
                .expect_err("invalid brightness should fail")
                .field(),
            "background_brightness"
        );

        let settings = AppSettings {
            window_width: Some(0),
            ..AppSettings::default()
        };
        assert_eq!(
            settings
                .validate()
                .expect_err("zero window width should fail")
                .field(),
            "window_width"
        );

        let settings = AppSettings {
            window_height: Some(0),
            ..AppSettings::default()
        };
        assert_eq!(
            settings
                .validate()
                .expect_err("zero window height should fail")
                .field(),
            "window_height"
        );
    }

    #[test]
    fn validation_rejects_invalid_registry_entries() {
        // 注册表分区的校验必须经 `AppSettings::validate` 透传——否则空信任 id
        // 等无效条目会被 load/update 接受。
        let settings = AppSettings {
            registry: InstanceRegistrySection {
                trusted_instances: vec!["  ".to_string()],
                ..InstanceRegistrySection::default()
            },
            ..AppSettings::default()
        };

        assert_eq!(
            settings
                .validate()
                .expect_err("empty trusted id should fail")
                .field(),
            "trusted_instances"
        );
    }

    #[test]
    fn registry_change_marks_registry_group() {
        let current = AppSettings::default();
        let changed = AppSettings {
            registry: InstanceRegistrySection {
                trusted_instances: vec!["a1b2c3".to_string()],
                ..InstanceRegistrySection::default()
            },
            ..current.clone()
        };

        assert_eq!(current.changed_groups(&changed), vec![SettingsGroup::Registry]);
    }
}
