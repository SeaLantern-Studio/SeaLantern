//! `sealantern-contract` 公共数据契约 crate。
//!
//! 定义跨宿主共享的 DTO、可序列化错误和配置模型。
//! 服务能力端口位于 `sealantern-application::port`，具体实现位于
//! `sealantern-feature` / `sealantern-application`，因此本 crate 不依赖任何项目实现层。

#![forbid(unsafe_code)]

/// 服务器自动任务相关模型。
pub mod automation;
/// 备份管理相关模型。
pub mod backup;
/// 服务器核心下载目录相关模型。
pub mod catalog;
/// 服务器控制台日志相关模型。
pub mod console;
/// 维度（主世界 / 下界 / 末地）模型。
pub mod dimension;
/// 下载任务管理相关模型。
pub mod download;
/// 接口契约错误类型。
pub mod error;
/// 实例发现视图相关模型。
pub mod instance;
/// Java 检测结果和安装信息模型。
pub mod java;
/// 旧版实例配置迁移相关模型。
pub mod legacy_migration;
/// 世界地图渲染相关模型。
pub mod map;
/// 在线隧道相关模型。
pub mod online;
/// 玩家查询相关模型。
pub mod player;
/// 网络代理配置模型。
pub mod proxy;
/// 服务器进程管理相关模型。
pub mod server;
/// 服务器配置（server.properties）相关模型。
pub mod server_config;
/// 服务器插件（`plugins` 目录）相关模型。
pub mod server_plugin;
/// 实例启动配置（`sl.json` 的 `startup` 段）相关模型。
pub mod server_startup;
/// 设置信息相关模型。
pub mod settings;
/// 系统资源信息相关模型。
pub mod system;
/// 应用更新检查相关模型。
pub mod update;

/// 备份管理模型。
pub use backup::{
    BackupContentType, BackupFormat, BackupItem, BackupSettings, CompressionLevel,
    CreateBackupRequest,
};
/// 服务器核心下载链接模型。
pub use catalog::DownloadLink;
/// 服务器控制台日志行模型。
pub use console::ConsoleLogLine;
/// 维度模型。
pub use dimension::Dimension;
/// 自动任务错误枚举。
pub use error::AutomationServiceError;
/// 备份管理错误枚举。
pub use error::BackupServiceError;
/// 服务器控制台日志错误枚举。
pub use error::ConsoleServiceError;
/// 下载任务管理错误枚举。
pub use error::DownloadServiceError;
/// 服务器实例管理错误枚举。
pub use error::InstanceServiceError;
/// Java 检测与校验错误枚举。
pub use error::JavaServiceError;
/// 旧版实例配置迁移错误枚举。
pub use error::LegacyMigrationServiceError;
/// 在线隧道服务错误枚举。
pub use error::OnlineTunnelServiceError;
/// 玩家列表查询错误枚举。
pub use error::PlayerAdminError;
pub use error::PlayerListError;
/// 玩家查询错误枚举。
pub use error::PlayerLookupError;
/// 玩家实时位置查询错误。
pub use error::PlayerPositionServiceError;
/// 服务端检查与实例供给计划失败类别。
pub use error::ProvisioningServiceError;
/// 服务器核心下载目录错误枚举。
pub use error::ServerCatalogServiceError;
/// 服务器配置（server.properties）错误枚举。
pub use error::ServerConfigServiceError;
/// 服务器插件管理错误枚举。
pub use error::ServerPluginServiceError;
/// 服务器进程管理错误枚举。
pub use error::ServerServiceError;
/// 实例启动配置管理错误枚举。
pub use error::ServerStartupServiceError;
/// 设置信息服务错误枚举。
pub use error::SettingsServiceError;
/// 系统资源信息服务错误枚举。
pub use error::SystemServiceError;
/// 应用更新检查错误枚举。
pub use error::UpdateCheckServiceError;
/// 应用更新安装错误枚举。
pub use error::UpdateInstallServiceError;
/// 世界地图渲染错误。
pub use error::WorldMapServiceError;
/// 实例发现视图模型。
pub use instance::{
    ClassifiedProblemEntry, DiscoveryProblemEntry, DiscoveryProblemKind, PendingInstance,
};
/// Java 检测结果和安装信息模型。
pub use java::{JavaDetectionReport, JavaDiscoveryError, JavaInfo};
/// 旧版实例配置迁移模型。
pub use legacy_migration::{
    LegacyMigrationEntry, LegacyMigrationEntryState, LegacyMigrationReport,
    LegacyMigrationSkipReason, LegacyMigrationStatus, MigratedLegacyInstance,
    SkippedLegacyInstance,
};
/// 世界地图渲染模型。
pub use map::{WorldMapImage, WorldMapInfo, WorldMapRegion, WorldMapRegionList, WorldMapRequest};
/// 在线隧道模型。
pub use online::{
    OnlineTunnelConnection, OnlineTunnelEvent, OnlineTunnelHostRequest, OnlineTunnelJoinRequest,
    OnlineTunnelMode, OnlineTunnelStatus,
};
/// 玩家查询模型。
pub use player::{
    BanEntryDto, OpEntryDto, PlayerEntryDto, PlayerPosition, PlayerPositions, PlayerProfile,
};
/// 网络代理配置模型。
pub use proxy::{ProxyConfigError, ProxyMode, ProxySettings};
/// 设置模型。
pub use settings::{
    AppSettings, CURRENT_CONFIG_VERSION, DEFAULT_ACRYLIC_BLUR_LEVEL, DEFAULT_TUNNEL_JOIN_PORT,
    DEFAULT_TUNNEL_LINK_LIFETIME, NullablePatch, PartialAppSettings, SettingsEntry,
    SettingsEntryType, SettingsGroup, SettingsGroupInfo, SettingsOption, SettingsOverview,
    SettingsValidationError, TUNNEL_LINK_LIFETIMES, UpdateResult,
};
/// 更新模型。
pub use update::{PendingUpdate, UpdateInfo, UpdateSource};
