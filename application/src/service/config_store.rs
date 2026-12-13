//! 基础配置与实例注册表共享的唯一配置存储。

use std::path::PathBuf;

use sealantern_contract::settings::InstanceRegistrySection;
use sealantern_feature::config::{SettingsError, SettingsManager};
use sealantern_infra::platform::AppLayout;
use tokio::sync::{Mutex, OnceCell};

/// 进程内唯一的设置管理器句柄。
///
/// 基础偏好服务和实例注册表服务共享本对象；各上层只通过自己的窄访问器操作
/// 数据分区，不能各自加载一份 `SettingsManager` 后互相覆盖。
pub struct ConfigStore {
    manager: OnceCell<Mutex<SettingsManager>>,
}

impl ConfigStore {
    /// 创建惰性加载的默认配置存储。
    pub fn new() -> Self {
        Self { manager: OnceCell::new() }
    }

    /// 使用已加载管理器构造存储，供应用装配和测试注入。
    pub fn with_manager(manager: SettingsManager) -> Self {
        Self {
            manager: OnceCell::new_with(Some(Mutex::new(manager))),
        }
    }

    /// 测试专用：判断惰性管理器是否已加载。
    #[cfg(test)]
    pub(super) fn is_initialized(&self) -> bool {
        self.manager.get().is_some()
    }

    /// 使用指定配置文件构造存储。
    pub async fn with_settings_file(path: impl Into<PathBuf>) -> Result<Self, SettingsError> {
        let manager = SettingsManager::load(path.into()).await?;
        Ok(Self::with_manager(manager))
    }

    /// 获取唯一管理器；并发首次加载只执行一次，失败后仍可重试。
    pub(super) async fn manager(&self) -> Result<&Mutex<SettingsManager>, SettingsError> {
        self.manager
            .get_or_try_init(|| async {
                SettingsManager::load_default()
                    .await
                    .map(Mutex::new)
                    .map_err(SettingsError::from)
            })
            .await
    }

    /// 从同一份已提交状态读取布局与注册表快照。
    pub(super) async fn layout_and_registry(
        &self,
    ) -> Result<(AppLayout, InstanceRegistrySection), SettingsError> {
        let manager = self.manager().await?;
        let mut guard = manager.lock().await;
        guard.refresh().await?;
        Ok(guard.layout_and_registry())
    }

    /// 读取当前注册表快照。
    /// 在文件事务锁内修改注册表；布局从本次磁盘最新注册表推导。
    pub(super) async fn update_registry<T: Send>(
        &self,
        edit: impl FnOnce(&AppLayout, &mut InstanceRegistrySection) -> Result<T, SettingsError> + Send,
    ) -> Result<T, SettingsError> {
        let manager = self.manager().await?;
        let mut guard = manager.lock().await;
        let (result, _) = guard.update_registry_with_layout(edit).await?;
        Ok(result)
    }
}

impl Default for ConfigStore {
    fn default() -> Self {
        Self::new()
    }
}
