//! 设置信息服务端口。

use async_trait::async_trait;
use sealantern_contract::SettingsServiceError;
use sealantern_contract::settings::{
    AppPreferences, PartialAppPreferences, PreferencesUpdateResult, SettingsOverview,
};

/// 设置管理宿主能力端口。
///
/// 配置模型及持久化语义由 `contract` 定义；本端口统一暴露设置概览、读取、更新、
/// 重置与导入导出能力，供不同宿主复用。
#[async_trait]
pub trait SettingsService: Send + Sync {
    /// 获取设置概览（所有分组及其设置项列表）。
    async fn settings_overview(&self) -> Result<SettingsOverview, SettingsServiceError>;

    /// 获取基础偏好，不包含实例注册表。
    ///
    /// 默认返回 [`SettingsServiceError::Unsupported`]，允许宿主分阶段接入新契约。
    async fn preferences(&self) -> Result<AppPreferences, SettingsServiceError> {
        Err(SettingsServiceError::Unsupported)
    }

    /// 替换基础偏好；不得修改注册表。
    ///
    /// 默认返回 [`SettingsServiceError::Unsupported`]，允许宿主分阶段接入新契约。
    async fn replace_preferences(
        &self,
        _preferences: AppPreferences,
    ) -> Result<PreferencesUpdateResult, SettingsServiceError> {
        Err(SettingsServiceError::Unsupported)
    }

    /// 部分更新并持久化当前设置。
    ///
    /// 默认返回 [`SettingsServiceError::Unsupported`]，允许宿主分阶段接入新契约。
    async fn update_partial(
        &self,
        _partial: PartialAppPreferences,
    ) -> Result<PreferencesUpdateResult, SettingsServiceError> {
        Err(SettingsServiceError::Unsupported)
    }

    /// 将基础偏好恢复为默认值，保留实例注册表。
    ///
    /// 默认返回 [`SettingsServiceError::Unsupported`]，允许宿主分阶段接入新契约。
    async fn reset_preferences(&self) -> Result<PreferencesUpdateResult, SettingsServiceError> {
        Err(SettingsServiceError::Unsupported)
    }

    /// 将当前设置导出为 JSON 字符串。
    ///
    /// 默认返回 [`SettingsServiceError::Unsupported`]，允许宿主分阶段接入新契约。
    async fn export_preferences_json(&self) -> Result<String, SettingsServiceError> {
        Err(SettingsServiceError::Unsupported)
    }

    /// 从 JSON 字符串导入并持久化设置。
    ///
    /// 默认返回 [`SettingsServiceError::Unsupported`]，允许宿主分阶段接入新契约。
    async fn import_preferences_json(
        &self,
        _json: &str,
    ) -> Result<PreferencesUpdateResult, SettingsServiceError> {
        Err(SettingsServiceError::Unsupported)
    }

    /// 枚举系统可用字体族名（去重、按不分大小写升序排序）。
    ///
    /// 默认返回 [`SettingsServiceError::Unsupported`]，允许宿主分阶段接入新契约。
    async fn system_fonts(&self) -> Result<Vec<String>, SettingsServiceError> {
        Err(SettingsServiceError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct OverviewOnlySettingsService;

    #[async_trait]
    impl SettingsService for OverviewOnlySettingsService {
        async fn settings_overview(&self) -> Result<SettingsOverview, SettingsServiceError> {
            Ok(SettingsOverview {
                groups: Vec::new(),
                total_entries: 0,
                configured_entries: 0,
            })
        }
    }

    #[tokio::test]
    async fn unimplemented_settings_operations_are_explicitly_unsupported() {
        let service = OverviewOnlySettingsService;

        assert!(matches!(service.preferences().await, Err(SettingsServiceError::Unsupported)));
        assert!(matches!(
            service
                .update_partial(PartialAppPreferences::default())
                .await,
            Err(SettingsServiceError::Unsupported)
        ));
        assert!(matches!(
            service.reset_preferences().await,
            Err(SettingsServiceError::Unsupported)
        ));
        assert_eq!(service.export_preferences_json().await, Err(SettingsServiceError::Unsupported));
        assert!(matches!(
            service.import_preferences_json("{}").await,
            Err(SettingsServiceError::Unsupported)
        ));
        assert_eq!(service.system_fonts().await, Err(SettingsServiceError::Unsupported));
    }
}
