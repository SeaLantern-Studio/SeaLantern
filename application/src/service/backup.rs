//! 服务器备份服务实现。
//!
//! 实现 [`crate::port::BackupService`] 能力端口，组合
//! [`CoreInstanceService`]（按实例定位服务器目录）与
//! [`CoreServerService`]（校验服务器已停止，冷备份前提）以及
//! `feature::backup` 的备份能力，向宿主提供备份的查询、创建、删除、
//! 恢复与设置管理。
//!
//! 错误分层：内部以应用层主错误 [`BackupError`] 为源头，暴露
//! [`BackupService`] 时统一转为接口契约错误 [`BackupServiceError`]。

use std::sync::{Arc, OnceLock, Weak};

use async_trait::async_trait;
use sealantern_contract::BackupServiceError;
use sealantern_contract::backup::{
    BackupDirectory, BackupItem, BackupSettings, CreateBackupRequest,
};
use sealantern_contract::server::ServerState;
use sealantern_core::instance::InstanceId;
use sealantern_infra::platform::AppLayout;

use super::{CoreInstanceService, CoreServerService, CoreSettingsService};
use crate::error::BackupError;
use crate::port::{BackupService, InstanceService, ServerService};

/// 恢复备份前要先停下、恢复后要重新读的东西（自动任务）。
///
/// 恢复备份会改变这台服务器的状态，这台服务器上的自动任务没有理由接着跑：恢复开始前停下它们
/// （不再开始新的、排队的移出、正在执行的取消，不能中途停的那一步做完），等它们的记录都写完
/// 再替换文件；恢复结束（成功或失败）后按恢复后的文件和数据库重新读。
///
/// 先后：收到请求就调 [`Self::restore_requested`]（检查备份期间自动任务的开服等结果），
/// 检查通过再 [`Self::before_restore`]，恢复结束后 [`Self::after_restore`]，最后放掉两个守卫。
#[async_trait]
pub trait RestoreHook: Send + Sync {
    /// 收到恢复请求、开始检查备份前调用。返回的守卫拿到恢复结束（检查不通过就马上放掉）：
    /// 拿着期间这台服务器上自动任务要开服的先等，检查通过就不开、不通过照常开。
    async fn restore_requested(&self, server_id: &str) -> Box<dyn Send>;
    /// 恢复开始前调用，等这台服务器的自动任务都停下才返回。返回的守卫在恢复结束后放掉，
    /// 放掉之前这台服务器不开始新的执行。
    async fn before_restore(&self, server_id: &str) -> Box<dyn Send>;
    /// 恢复结束（成功或失败）后、守卫放掉之前调用：按现在的文件和数据库重新读。
    async fn after_restore(&self, server_id: &str);
}

/// 基于实例目录与服务器状态校验的备份服务实现。
pub struct CoreBackupService {
    instance_service: Arc<CoreInstanceService>,
    server_service: Arc<CoreServerService>,
    settings_service: Arc<CoreSettingsService>,
    /// 见 [`RestoreHook`]。自动任务服务要用备份服务（备份动作），所以建好之后再接上，
    /// 用弱引用，不互相拿着。
    restore_hook: OnceLock<Weak<dyn RestoreHook>>,
}

impl CoreBackupService {
    /// 创建使用指定实例、服务器进程与设置服务的备份服务。
    ///
    /// 备份目录布局在每次操作时从设置解析（`registry.main_resource_dir`
    /// 运行时可改），而不是在构造时缓存——这样资源目录覆盖值的改动
    /// 立即生效，旧目录上的存量备份由备份归属决策另行处理。
    pub fn new(
        instance_service: Arc<CoreInstanceService>,
        server_service: Arc<CoreServerService>,
        settings_service: Arc<CoreSettingsService>,
    ) -> Self {
        Self {
            instance_service,
            server_service,
            settings_service,
            restore_hook: OnceLock::new(),
        }
    }

    /// 接上恢复备份前后要通知的（见 [`RestoreHook`]），只接一次。
    pub fn set_restore_hook(&self, hook: Weak<dyn RestoreHook>) {
        let _ = self.restore_hook.set(hook);
    }

    /// 解析当前应用目录布局。
    async fn layout(&self) -> Result<AppLayout, BackupError> {
        self.settings_service
            .layout()
            .await
            .map_err(|source| BackupError::OperationFailed { source: Box::new(source) })
    }

    /// 校验服务器已停止（冷备份前提），返回其实例记录。
    ///
    /// 实例不存在或服务器仍在运行时分别返回 [`BackupError::NotFound`]
    /// 与 [`BackupError::ServerRunning`]。
    async fn require_stopped_instance(
        &self,
        server_id: &str,
    ) -> Result<sealantern_core::instance::Instance, BackupError> {
        let instance_id =
            InstanceId::new(server_id.to_owned()).map_err(|_| BackupError::InvalidInput)?;

        let instance = self
            .instance_service
            .find(&instance_id)
            .await
            .map_err(BackupError::from)?
            .ok_or(BackupError::NotFound)?;

        let status = self
            .server_service
            .status(&instance_id)
            .await
            .map_err(BackupError::from)?;

        if status.state != ServerState::Stopped {
            return Err(BackupError::ServerRunning);
        }

        Ok(instance)
    }
}

#[async_trait]
impl BackupService for CoreBackupService {
    async fn list(&self, server_id: &str) -> Result<Vec<BackupItem>, BackupServiceError> {
        sealantern_feature::backup::get_backup_list(server_id.to_owned(), self.layout().await?)
            .await
            .map_err(BackupError::from)
            .map_err(Into::into)
    }

    async fn directory(
        &self,
        server_id: Option<&str>,
    ) -> Result<BackupDirectory, BackupServiceError> {
        sealantern_feature::backup::get_backup_dir(
            server_id.map(str::to_owned),
            self.layout().await?,
        )
        .await
        .map_err(BackupError::from)
        .map_err(Into::into)
    }

    async fn create(&self, request: CreateBackupRequest) -> Result<BackupItem, BackupServiceError> {
        let instance = self.require_stopped_instance(&request.server_id).await?;
        let directory = instance.directory.clone();
        let layout = self.layout().await?;

        // 回调在 feature 的阻塞任务内部被再次调用，用于关闭「状态检查后、实际
        // 落盘前服务器被并发启动」的竞态窗口：此时同步查询一次进程表复核。
        let check_server_stopped = {
            let server = self.server_service.clone();
            let instance = instance.clone();
            move |_server_id: &str| server.server_stopped(&instance)
        };

        sealantern_feature::backup::create_backup(request, directory, layout, check_server_stopped)
            .await
            .map_err(BackupError::from)
            .map_err(Into::into)
    }

    async fn delete(&self, backup_id: &str) -> Result<(), BackupServiceError> {
        sealantern_feature::backup::delete_backup(backup_id.to_owned(), self.layout().await?)
            .await
            .map_err(BackupError::from)
            .map_err(Into::into)
    }

    async fn restore(&self, backup_id: &str, server_id: &str) -> Result<(), BackupServiceError> {
        // 先登记请求：之后自动任务要开服的等这次的检查结果（检查服务器停着之前登记，
        // 检查完到真正恢复之间不会被自动任务启动起来）
        let hook = self.restore_hook.get().and_then(Weak::upgrade);
        let request = match &hook {
            Some(hook) => Some(hook.restore_requested(server_id).await),
            None => None,
        };
        let instance = self.require_stopped_instance(server_id).await?;
        let directory = instance.directory.clone();
        let layout = self.layout().await?;

        // 与 create 相同的竞态窗口防护：阻塞任务内部同步复核服务器状态。
        let check_server_stopped = {
            let server = self.server_service.clone();
            let instance = instance.clone();
            move |_server_id: &str| server.server_stopped(&instance)
        };

        // 先确认这个备份在、是这台服务器的，压缩包在、解得开、内容齐，解到临时目录，再停自动
        // 任务：无效的请求、缺包损坏的备份不打断它们（停下来的那段时间也只剩替换文件）
        let prepared = sealantern_feature::backup::prepare_restore(
            backup_id.to_owned(),
            server_id.to_owned(),
            directory,
            layout.clone(),
        )
        .await
        .map_err(BackupError::from)?;
        let pause = match &hook {
            Some(hook) => Some(hook.before_restore(server_id).await),
            None => None,
        };

        // 等自动任务停下期间服务器可能又被启动了：恢复里面会再查一次，那时在运行就不恢复
        let restored =
            sealantern_feature::backup::apply_restore(prepared, layout, check_server_stopped)
                .await
                .map_err(BackupError::from)
                .map_err(Into::into);
        if let Some(hook) = &hook {
            hook.after_restore(server_id).await;
        }
        drop(pause);
        drop(request);
        restored
    }

    async fn settings(&self, server_id: &str) -> Result<BackupSettings, BackupServiceError> {
        sealantern_feature::backup::get_backup_settings(server_id.to_owned(), self.layout().await?)
            .await
            .map_err(BackupError::from)
            .map_err(Into::into)
    }

    async fn update_settings(
        &self,
        server_id: &str,
        settings: BackupSettings,
    ) -> Result<(), BackupServiceError> {
        sealantern_feature::backup::update_backup_settings(
            server_id.to_owned(),
            settings,
            self.layout().await?,
        )
        .await
        .map_err(BackupError::from)
        .map_err(Into::into)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tempfile::tempdir;

    use super::*;

    /// 构造测试用备份服务（临时实例目录 + 独立 server/settings 服务）。
    async fn test_service() -> CoreBackupService {
        let dir = tempdir().expect("create temp dir");
        let manager =
            sealantern_feature::config::SettingsManager::load(dir.path().join("settings.json"))
                .await
                .expect("create settings manager");
        let settings = Arc::new(crate::service::CoreSettingsService::with_manager(manager));
        let instance = Arc::new(CoreInstanceService::new(settings.clone()));
        let server = Arc::new(CoreServerService::new(instance.clone(), settings.clone()));
        CoreBackupService::new(instance, server, settings)
    }

    /// 数恢复前停自动任务的次数。
    #[derive(Default)]
    struct CountingHook(std::sync::atomic::AtomicUsize);

    #[async_trait]
    impl RestoreHook for CountingHook {
        async fn restore_requested(&self, _server_id: &str) -> Box<dyn Send> {
            Box::new(())
        }

        async fn before_restore(&self, _server_id: &str) -> Box<dyn Send> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::new(())
        }

        async fn after_restore(&self, _server_id: &str) {}
    }

    /// 备份清单还在、压缩包丢了或坏了：在停下自动任务之前就发现，不打断它们；好的备份才停。
    #[tokio::test]
    async fn broken_backups_are_found_before_tasks_are_stopped() {
        use sealantern_contract::backup::{BackupContentType, BackupFormat, CompressionLevel};
        use sealantern_core::instance::{InstanceSpec, LocalLaunch, StartupMode};

        let root = tempdir().expect("create temp dir");
        let manager =
            sealantern_feature::config::SettingsManager::load(root.path().join("settings.json"))
                .await
                .expect("create settings manager");
        let settings = Arc::new(crate::service::CoreSettingsService::with_manager(manager));
        let instance = Arc::new(CoreInstanceService::new(settings.clone()));
        let server = Arc::new(CoreServerService::new(instance.clone(), settings.clone()));
        let directory = root.path().join("instances").join("srv");
        std::fs::create_dir_all(directory.join("world")).unwrap();
        std::fs::write(directory.join("world/level.dat"), b"old").unwrap();
        InstanceService::create(
            instance.as_ref(),
            InstanceSpec {
                id: InstanceId::new("srv").unwrap(),
                name: "测试服".into(),
                aliases: Vec::new(),
                core_type: "paper".into(),
                core_version: "1.20.4".into(),
                game_version: "1.20.4".into(),
                required_java: None,
                directory: directory.clone(),
                port: 25565,
                max_memory_mib: 1024,
                min_memory_mib: 512,
                created_at_unix_secs: 0,
                last_started_at_unix_secs: None,
                server_metadata: None,
                launch: LocalLaunch {
                    startup_mode: StartupMode::Jar,
                    startup_target: Some(directory.join("server.jar")),
                    custom_command: None,
                    custom_executable: None,
                    custom_arguments: Vec::new(),
                    java_executable: None,
                    jvm_arguments: Vec::new(),
                },
            },
        )
        .await
        .unwrap();
        let service = CoreBackupService::new(instance, server, settings);
        let hook = Arc::new(CountingHook::default());
        let as_hook: Arc<dyn RestoreHook> = hook.clone();
        service.set_restore_hook(Arc::downgrade(&as_hook));
        let stopped = || hook.0.load(std::sync::atomic::Ordering::SeqCst);

        let backup = service
            .create(CreateBackupRequest {
                server_id: "srv".into(),
                contents: vec![BackupContentType::World],
                format: BackupFormat::Zip,
                compression_level: CompressionLevel::Low,
                name: None,
            })
            .await
            .unwrap();
        let archive = service
            .directory(Some("srv"))
            .await
            .unwrap()
            .server_dir
            .map(std::path::PathBuf::from)
            .unwrap()
            .join(format!("{}.zip", backup.id));
        let good = std::fs::read(&archive).unwrap();

        std::fs::remove_file(&archive).unwrap();
        assert!(service.restore(&backup.id, "srv").await.is_err());
        assert_eq!(stopped(), 0, "缺包时不停自动任务");

        std::fs::write(&archive, b"not a zip").unwrap();
        assert!(service.restore(&backup.id, "srv").await.is_err());
        assert_eq!(stopped(), 0, "损坏时不停自动任务");

        std::fs::write(&archive, &good).unwrap();
        std::fs::write(directory.join("world/level.dat"), b"new").unwrap();
        service.restore(&backup.id, "srv").await.unwrap();
        assert_eq!(stopped(), 1);
        assert_eq!(std::fs::read(directory.join("world/level.dat")).unwrap(), b"old");
    }

    #[tokio::test]
    async fn list_returns_empty_for_unknown_server() {
        let service = test_service().await;
        let items = service.list("missing").await.expect("list should succeed");
        assert!(items.is_empty(), "unknown server should have no backups");
    }

    #[tokio::test]
    async fn settings_returns_defaults_for_unknown_server() {
        let service = test_service().await;
        let settings = service
            .settings("missing")
            .await
            .expect("settings should succeed");
        assert_eq!(settings, BackupSettings::default());
    }
}
