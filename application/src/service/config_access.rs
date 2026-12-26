//! 共享设置文件的窄业务访问器。

use std::sync::Arc;

use sealantern_contract::settings::InstanceRegistrySection;
use sealantern_feature::config::SettingsError;
use sealantern_infra::platform::AppLayout;

use super::config_store::ConfigStore;

/// 实例服务可见的配置能力：一致布局快照及注册表事务。
///
/// 此句柄不暴露基础偏好、不暴露 `SettingsManager`，但与基础设置服务共享同一个
/// `ConfigStore` 和同一个内存状态。
#[derive(Clone)]
pub struct InstanceRegistryAccess {
    store: Arc<ConfigStore>,
}

impl InstanceRegistryAccess {
    pub fn new(store: Arc<ConfigStore>) -> Self {
        Self { store }
    }

    /// 获取同一份已提交状态中的目录布局和实例注册表。
    pub async fn snapshot(&self) -> Result<(AppLayout, InstanceRegistrySection), SettingsError> {
        self.store.layout_and_registry().await
    }

    /// 修改注册表。布局在文件事务锁内、根据磁盘最新 registry 推导。
    pub async fn update<T: Send>(
        &self,
        edit: impl FnOnce(&AppLayout, &mut InstanceRegistrySection) -> Result<T, SettingsError> + Send,
    ) -> Result<T, SettingsError> {
        self.store.update_registry(edit).await
    }
}
