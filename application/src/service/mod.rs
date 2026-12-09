//! 应用层服务实现模块。
//!
//! 存放各类宿主能力的默认实现（如 [`CoreInstanceService`]、[`CoreSystemService`]、
//! [`CoreServerService`]、[`CoreDownloadService`]、[`CoreAutomationService`]、
//! [`CoreJavaService`]、[`CoreServerCatalogService`]、[`CoreProvisioningService`]、
//! [`CoreOnlineTunnelService`]、[`CoreUpdateInstallService`]），实现
//! `application::port` 的能力端口，由 `services` 装配层组装进应用服务容器。

mod automation;
mod backup;
mod catalog;
mod command_capture;
mod console;
mod download;
mod instance;
mod java;
mod log_recorder;
mod map;
mod network_settings;
mod notification;
mod online_tunnel;
mod player;
mod player_position;
mod provisioning;
mod proxy_monitoring;
mod server;
mod server_config;
mod server_plugin;
mod server_startup;
mod settings;
mod system;
mod update;
mod update_install;

pub use automation::{
    AutomationChanged, AutomationHost, CoreAutomationService, ForegroundCheck, HostError,
    ServerHost,
};
pub use backup::CoreBackupService;
pub use catalog::CoreServerCatalogService;
pub use command_capture::{CaptureError, capture_command_output};
pub use console::CoreConsoleService;
pub use download::CoreDownloadService;
pub use instance::CoreInstanceService;
pub use java::CoreJavaService;
pub use log_recorder::{
    LogEvent, LogRecorder, append_detached_system_log, deregister_capture_sender,
    forward_to_capture_senders, register_capture_sender, subscribe_log_events,
};
pub use map::CoreWorldMapService;
pub use notification::{SystemNotifications, SystemNotifier};
pub use online_tunnel::CoreOnlineTunnelService;
pub use player::CorePlayerService;
pub use player_position::CorePlayerPositionService;
pub use provisioning::CoreProvisioningService;
pub use proxy_monitoring::ProxyMonitoringService;
pub use server::{CoreServerService, ServerLifecycleEvent, ServerLifecycleKind};
pub use server_config::CoreServerConfigService;
pub use server_plugin::CoreServerPluginService;
pub use server_startup::CoreServerStartupService;
pub use settings::CoreSettingsService;
pub use system::CoreSystemService;
pub use update::CoreUpdateCheckService;
pub use update_install::CoreUpdateInstallService;
