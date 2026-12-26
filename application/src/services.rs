//! 应用服务自托管容器（装配层）。
//!
//! 在进程内持有一组共享应用服务，具体由 Tauri / HTTP 等宿主的 composition root
//! 显式构造和持有。本模块只负责把 [`CoreInstanceService`] 等实现装配进容器，
//! 不承载业务逻辑，也不提供隐式的全局 service locator。
//!
//! `AppServices` 是内部 `Arc` 的轻量句柄（clone 廉价 → 可跨 async 边界随处持有）。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::error::InstanceError;
use crate::host::HostCapabilities;
use crate::plugin::{ApplicationPluginReadHost, CorePluginService, PluginServiceError};
use crate::port::OnlineTunnelService;
use crate::service::{
    CoreAutomationService, CoreBackupService, CoreConsoleService, CoreDownloadService,
    CoreInstanceService, CoreJavaService, CoreLegacyMigrationService, CoreOnlineTunnelService,
    CorePlayerPositionService, CorePlayerService, CoreProvisioningService,
    CoreServerCatalogService, CoreServerConfigService, CoreServerPluginService, CoreServerService,
    CoreServerStartupService, CoreSettingsService, CoreSystemService, CoreUpdateCheckService,
    CoreUpdateInstallService, CoreWorldMapService, ProxyMonitoringService, ServerHost,
};

/// 应用服务聚合句柄；由宿主 composition root 创建并显式传递。
#[derive(Clone)]
pub struct AppServices {
    inner: Arc<AppServicesInner>,
}

/// 被 `AppServices` 持有的服务聚合。
///
/// 各服务以 `Arc<T>` 持有，便于便捷访问函数直接对外暴露共享句柄；
/// 后续新增服务只需在此加一个 `Arc<XxxService>` 字段，并在宿主状态或适配器
/// 中通过 [`AppServices`] 访问，无需引入新的全局访问函数。
pub struct AppServicesInner {
    background_started: AtomicBool,
    /// 宿主有哪些能力（入口说明）。
    host_capabilities: HostCapabilities,
    /// 服务器备份管理服务。
    pub backup: Arc<CoreBackupService>,
    /// 下载任务管理服务。
    pub download: Arc<CoreDownloadService>,
    /// 服务器实例记录管理服务。
    pub instance: Arc<CoreInstanceService>,
    /// 旧版实例配置迁移服务。
    pub legacy_migration: Arc<CoreLegacyMigrationService>,
    /// Java 环境检测与校验服务。
    pub java: Arc<CoreJavaService>,
    /// 在线隧道服务。
    pub online_tunnel: Arc<CoreOnlineTunnelService>,
    /// 服务器目录（类型 / 版本 / 下载详情）服务。
    pub catalog: Arc<CoreServerCatalogService>,
    /// 服务端检查与供给计划服务。
    pub provisioning: Arc<CoreProvisioningService>,
    /// 服务器进程管理服务。
    pub server: Arc<CoreServerService>,
    /// 服务器配置（server.properties）服务。
    pub server_config: Arc<CoreServerConfigService>,
    /// 服务器插件（plugins 目录）服务。
    pub server_plugin: Arc<CoreServerPluginService>,
    /// 实例启动配置（sl.json 的 startup 段）服务。
    pub server_startup: Arc<CoreServerStartupService>,
    /// 服务器控制台日志服务。
    pub console: Arc<CoreConsoleService>,
    /// 服务器自动任务服务。
    pub automation: Arc<CoreAutomationService>,
    /// 设置信息服务。
    pub settings: Arc<CoreSettingsService>,
    /// 系统代理轮询服务。
    pub proxy_monitoring: Arc<ProxyMonitoringService>,
    /// 系统资源信息服务。
    pub system: Arc<CoreSystemService>,
    /// 应用更新检查服务。
    pub update: Arc<CoreUpdateCheckService>,
    /// 应用更新安装服务。
    pub update_install: Arc<CoreUpdateInstallService>,
    /// 玩家查询服务。
    pub player: Arc<CorePlayerService>,
    /// 玩家实时位置服务（RCON）。
    pub player_position: Arc<CorePlayerPositionService>,
    /// 世界地图渲染服务（含磁盘缓存）。
    pub world_map: Arc<CoreWorldMapService>,
    /// 惰性初始化的应用插件服务。
    plugin: tokio::sync::OnceCell<Arc<CorePluginService>>,
}

impl AppServices {
    /// 从既有设置服务构造句柄（供宿主装配和测试注入）。
    ///
    /// 实例服务依赖设置服务提供目录布局与名单，必须由同一份 `settings`
    /// 派生；服务器进程服务共享同一实例服务句柄。`capabilities` 是宿主有哪些能力。
    pub fn from_inner(settings: Arc<CoreSettingsService>, capabilities: HostCapabilities) -> Self {
        let registry = settings.instance_registry_access();
        let instance = Arc::new(CoreInstanceService::with_registry_access(registry.clone()));
        let legacy_migration = Arc::new(CoreLegacyMigrationService::new(
            instance.clone(),
            settings.clone(),
            registry,
            instance.mutation_lock(),
        ));
        let server = Arc::new(CoreServerService::new(instance.clone(), settings.clone()));
        let backup =
            Arc::new(CoreBackupService::new(instance.clone(), server.clone(), settings.clone()));
        let automation = CoreAutomationService::new(
            instance.clone(),
            ServerHost {
                server: server.clone(),
                settings: settings.clone(),
                backup: backup.clone(),
            },
            capabilities,
        );
        // 恢复备份前停下这台服务器的自动任务，恢复后重新读
        let hook: Arc<dyn crate::service::RestoreHook> = automation.clone();
        backup.set_restore_hook(Arc::downgrade(&hook));
        Self {
            inner: Arc::new(AppServicesInner {
                background_started: AtomicBool::new(false),
                host_capabilities: capabilities,
                backup: backup.clone(),
                download: Arc::new(CoreDownloadService::new()),
                console: Arc::new(CoreConsoleService::new(instance.clone())),
                automation,
                system: Arc::new(CoreSystemService::new(
                    instance.clone(),
                    server.clone(),
                    settings.clone(),
                )),
                server: server.clone(),
                server_config: Arc::new(CoreServerConfigService),
                server_plugin: Arc::new(CoreServerPluginService::new(instance.clone())),
                server_startup: Arc::new(CoreServerStartupService::new(instance.clone())),
                instance: instance.clone(),
                legacy_migration,
                java: Arc::new(CoreJavaService),
                online_tunnel: Arc::new(CoreOnlineTunnelService::default()),
                catalog: Arc::new(CoreServerCatalogService),
                provisioning: Arc::new(CoreProvisioningService),
                settings,
                proxy_monitoring: Arc::new(ProxyMonitoringService::new()),
                update: Arc::new(CoreUpdateCheckService::new()),
                update_install: Arc::new(CoreUpdateInstallService),
                world_map: Arc::new(CoreWorldMapService::new(instance.clone(), server.clone())),
                player: Arc::new(CorePlayerService::new(instance.clone(), server.clone())),
                player_position: Arc::new(CorePlayerPositionService::new(instance, server.clone())),
                plugin: tokio::sync::OnceCell::new(),
            }),
        }
    }

    /// 异步构造应用服务句柄，并启动由容器拥有的后台服务。
    ///
    /// 每个宿主的 composition root 只应调用一次；这是一个为当前宿主创建
    /// 独立服务图的构造器，不是进程级共享入口。构造后的句柄应通过宿主
    /// 状态显式传给 handler / command，而不是在业务代码中重复构造。
    ///
    /// 设置服务先行就绪（实例目录布局/名单的读取来源），实例服务由此派生。
    ///
    /// `capabilities` 是这个宿主有哪些能力（见 [`HostCapabilities`]），每个入口必须说明，
    /// 之后不变。
    pub async fn build(capabilities: HostCapabilities) -> Result<Self, InstanceError> {
        let services = Self::from_inner(Arc::new(CoreSettingsService::new()), capabilities);
        services.start_background_services().await;
        Ok(services)
    }

    /// 宿主有哪些能力（入口在 [`Self::build`] 时说明）。
    pub fn host_capabilities(&self) -> HostCapabilities {
        self.inner.host_capabilities
    }

    /// 访问服务器备份管理服务（`Arc` 共享句柄，clone 廉价）。
    pub fn backup(&self) -> &Arc<CoreBackupService> {
        &self.inner.backup
    }

    /// 访问下载任务管理服务（`Arc` 共享句柄，clone 廉价）。
    pub fn download(&self) -> &Arc<CoreDownloadService> {
        &self.inner.download
    }

    /// 访问实例管理服务（`Arc` 共享句柄，clone 廉价）。
    pub fn instance(&self) -> &Arc<CoreInstanceService> {
        &self.inner.instance
    }

    /// 访问旧版实例配置迁移服务（`Arc` 共享句柄，clone 廉价）。
    pub fn legacy_migration(&self) -> &Arc<CoreLegacyMigrationService> {
        &self.inner.legacy_migration
    }

    /// 访问 Java 环境检测与校验服务（`Arc` 共享句柄，clone 廉价）。
    pub fn java(&self) -> &Arc<CoreJavaService> {
        &self.inner.java
    }

    /// 访问在线隧道服务（`Arc` 共享句柄，clone 廉价）。
    pub fn online_tunnel(&self) -> &Arc<CoreOnlineTunnelService> {
        &self.inner.online_tunnel
    }

    /// 访问服务器目录服务（`Arc` 共享句柄，clone 廉价）。
    pub fn catalog(&self) -> &Arc<CoreServerCatalogService> {
        &self.inner.catalog
    }

    /// 访问服务端检查与供给计划服务。
    pub fn provisioning(&self) -> &Arc<CoreProvisioningService> {
        &self.inner.provisioning
    }

    /// 访问服务器进程管理服务（`Arc` 共享句柄，clone 廉价）。
    pub fn server(&self) -> &Arc<CoreServerService> {
        &self.inner.server
    }

    /// 访问服务器配置（server.properties）服务（`Arc` 共享句柄，clone 廉价）。
    pub fn server_config(&self) -> &Arc<CoreServerConfigService> {
        &self.inner.server_config
    }

    /// 访问服务器插件（plugins 目录）服务（`Arc` 共享句柄，clone 廉价）。
    pub fn server_plugin(&self) -> &Arc<CoreServerPluginService> {
        &self.inner.server_plugin
    }

    /// 访问实例启动配置服务（`Arc` 共享句柄，clone 廉价）。
    pub fn server_startup(&self) -> &Arc<CoreServerStartupService> {
        &self.inner.server_startup
    }

    /// 访问服务器控制台日志服务（`Arc` 共享句柄，clone 廉价）。
    pub fn console(&self) -> &Arc<CoreConsoleService> {
        &self.inner.console
    }

    /// 访问设置信息服务（`Arc` 共享句柄，clone 廉价）。
    pub fn settings(&self) -> &Arc<CoreSettingsService> {
        &self.inner.settings
    }

    /// 加载持久化设置并同步全局网络运行时。
    ///
    /// 代理同步失败会在返回的错误中体现（宿主决定是否降级启动），
    /// 但系统代理轮询始终启动：设置初始化失败仅表示网络运行时尚未
    /// 按持久化设置同步，此时使用默认直连；系统代理恢复后由轮询或
    /// 后续设置操作的重试自动跟上。
    pub async fn initialize_network_settings(
        &self,
    ) -> Result<(), sealantern_contract::SettingsServiceError> {
        let settings_result = self.inner.settings.initialize().await;
        if self.inner.proxy_monitoring.start().await {
            tracing::info!(
                target: "sealantern.application.proxy_monitoring",
                poll_interval_seconds = 3,
                "system proxy monitoring started"
            );
        }
        settings_result
    }

    /// 停止由服务容器启动的后台任务并关闭活动在线隧道。
    ///
    /// 所有步骤都是幂等的；自动任务、服务器退出检查和代理监控的停止不会失败，在线隧道的
    /// 底层错误则返回给宿主记录。宿主退出前应调用此方法，而不是依赖
    /// 丢弃句柄触发后台任务结束。
    pub async fn shutdown(&self) -> Result<(), sealantern_contract::OnlineTunnelServiceError> {
        self.inner.automation.stop_scheduler().await;
        self.inner.server.stop_exit_watcher();
        self.inner.proxy_monitoring.stop().await;
        self.inner.online_tunnel.shutdown().await
    }

    /// 访问服务器自动任务服务（`Arc` 共享句柄，clone 廉价）。
    pub fn automation(&self) -> &Arc<CoreAutomationService> {
        &self.inner.automation
    }

    async fn start_background_services(&self) {
        if self
            .inner
            .background_started
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        // 删除上次运行中断（崩溃或下载途中退出）时留下、超过一天没修改的下载临时文件。
        tokio::task::spawn_blocking(sealantern_infra::download::cleanup_stale_parts);
        self.inner.server.start_exit_watcher();
        if self.inner.automation.start_scheduler().await {
            tracing::info!(
                target: "sealantern.application.automation",
                "automation scheduler started"
            );
        }
    }

    /// 访问系统资源信息服务（`Arc` 共享句柄，clone 廉价）。
    pub fn system(&self) -> &Arc<CoreSystemService> {
        &self.inner.system
    }

    /// 访问应用更新检查服务（`Arc` 共享句柄，clone 廉价）。
    pub fn update(&self) -> &Arc<CoreUpdateCheckService> {
        &self.inner.update
    }

    /// 访问应用更新安装服务（`Arc` 共享句柄，clone 廉价）。
    pub fn update_install(&self) -> &Arc<CoreUpdateInstallService> {
        &self.inner.update_install
    }

    /// 访问玩家查询服务（`Arc` 共享句柄，clone 廉价）。
    pub fn player(&self) -> &Arc<CorePlayerService> {
        &self.inner.player
    }

    /// 访问世界地图渲染服务（`Arc` 共享句柄，clone 廉价）。
    pub fn world_map(&self) -> &Arc<CoreWorldMapService> {
        &self.inner.world_map
    }

    /// 访问玩家实时位置服务（`Arc` 共享句柄，clone 廉价）。
    pub fn player_position(&self) -> &Arc<CorePlayerPositionService> {
        &self.inner.player_position
    }

    /// 获取应用插件服务；首次调用才打开策略数据库，避免阻塞常规启动路径。
    ///
    /// 插件根目录由设置服务按当前布局解析（主资源目录可经
    /// `registry.main_resource_dir` 覆盖），不再写死默认数据目录。
    pub async fn plugin(&self) -> Result<&Arc<CorePluginService>, PluginServiceError> {
        let system = self.inner.system.clone();
        let instance = self.inner.instance.clone();
        let server = self.inner.server.clone();
        let settings = self.inner.settings.clone();
        self.inner
            .plugin
            .get_or_try_init(move || async move {
                let root = settings
                    .layout()
                    .await
                    .map_err(|error| PluginServiceError::Initialization(error.to_string()))?
                    .plugins_dir();
                CorePluginService::open_with_read_host(
                    &root,
                    root.join("data"),
                    root.join("plugin-state.sqlite"),
                    Some(Arc::new(ApplicationPluginReadHost::new(system, instance, server, &root))),
                )
                .await
                .map(Arc::new)
            })
            .await
    }
}
