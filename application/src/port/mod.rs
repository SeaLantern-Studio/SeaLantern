//! 应用层服务端口。
//!
//! 这里定义面向业务能力的异步 trait；端口使用的 DTO 和错误由
//! `sealantern-contract` 提供，具体实现由应用层装配 `feature` 能力完成。

pub mod automation;
pub mod backup;
pub mod catalog;
pub mod console;
pub mod download;
pub mod instance;
pub mod java;
pub mod map;
pub mod notification;
pub mod online;
pub mod player_position;
pub mod players;
pub mod provisioning;
pub mod server;
pub mod server_config;
pub mod server_plugin;
pub mod server_startup;
pub mod settings;
pub mod system;
pub mod update;

pub use automation::{AutomationService, DequeueTarget, ForegroundCheck};
pub use backup::BackupService;
pub use catalog::ServerCatalogService;
pub use console::ConsoleService;
pub use download::DownloadService;
pub use instance::{InstanceDiscoveryView, InstanceService};
pub use java::JavaService;
pub use map::WorldMapService;
pub use notification::SystemNotifier;
pub use online::OnlineTunnelService;
pub use player_position::PlayerPositionService;
pub use players::{PlayerAdminService, PlayerListService, PlayerLookupService};
pub use provisioning::ProvisioningService;
pub use server::ServerService;
pub use server_config::ServerConfigService;
pub use server_plugin::ServerPluginService;
pub use server_startup::ServerStartupService;
pub use settings::SettingsService;
pub use system::SystemService;
pub use update::{UpdateCheckService, UpdateInstallService};
