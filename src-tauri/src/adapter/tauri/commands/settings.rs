//! 设置管理 Tauri 命令。

use std::sync::Arc;

use sealantern_application::port::SettingsService;
use sealantern_application::service::CoreSettingsService;
use sealantern_application::services::AppServices;
use sealantern_contract::SettingsServiceError;
use sealantern_contract::settings::{
    AppPreferences, NUMBER_LIMITS, NumberLimit, PartialAppPreferences, PreferencesUpdateResult,
    SettingsOverview,
};
use tauri::{AppHandle, Manager, State};

use crate::desktop::{AutoLightweightState, tray};

/// 获取宿主注入的设置管理服务句柄。
fn settings_service(services: &AppServices) -> Arc<CoreSettingsService> {
    services.settings().clone()
}

/// 获取设置概览（所有分组及其设置项列表）。
#[tauri::command(rename_all = "snake_case")]
pub async fn settings_overview(
    services: State<'_, AppServices>,
) -> Result<SettingsOverview, SettingsServiceError> {
    settings_service(&services).settings_overview().await
}

/// 获取基础偏好，不包含实例注册表。
#[tauri::command(rename_all = "snake_case")]
pub async fn get_settings(
    services: State<'_, AppServices>,
) -> Result<AppPreferences, SettingsServiceError> {
    settings_service(&services).preferences().await
}

/// 设置页直接输入数字的几项的取值范围（后端保存时按同一份检查）：设置页在输入框下提示用。
#[tauri::command(rename_all = "snake_case")]
pub async fn get_settings_number_limits() -> std::collections::BTreeMap<String, NumberLimit> {
    NUMBER_LIMITS
        .iter()
        .map(|(field, limit)| ((*field).to_owned(), *limit))
        .collect()
}

/// 替换基础偏好。保留命令参数名 `settings` 以兼容旧前端请求形状。
#[tauri::command(rename_all = "snake_case")]
pub async fn update_settings(
    app: AppHandle,
    services: State<'_, AppServices>,
    settings: AppPreferences,
) -> Result<PreferencesUpdateResult, SettingsServiceError> {
    let result = settings_service(&services)
        .replace_preferences(settings)
        .await?;
    sync_auto_lightweight(&app, &result.settings);
    Ok(result)
}

/// 部分更新当前设置。
#[tauri::command(rename_all = "snake_case")]
pub async fn update_settings_partial(
    app: AppHandle,
    services: State<'_, AppServices>,
    partial: PartialAppPreferences,
) -> Result<PreferencesUpdateResult, SettingsServiceError> {
    let result = settings_service(&services).update_partial(partial).await?;
    sync_auto_lightweight(&app, &result.settings);
    Ok(result)
}

/// 恢复默认基础偏好，保留实例注册表。
#[tauri::command(rename_all = "snake_case")]
pub async fn reset_settings(
    app: AppHandle,
    services: State<'_, AppServices>,
) -> Result<PreferencesUpdateResult, SettingsServiceError> {
    let result = settings_service(&services).reset_preferences().await?;
    sync_auto_lightweight(&app, &result.settings);
    Ok(result)
}

/// 导出当前设置为 JSON 字符串。
#[tauri::command(rename_all = "snake_case")]
pub async fn export_settings(
    services: State<'_, AppServices>,
) -> Result<String, SettingsServiceError> {
    settings_service(&services).export_preferences_json().await
}

/// 从 JSON 字符串导入设置。
#[tauri::command(rename_all = "snake_case")]
pub async fn import_settings(
    app: AppHandle,
    services: State<'_, AppServices>,
    json: String,
) -> Result<PreferencesUpdateResult, SettingsServiceError> {
    let result = settings_service(&services)
        .import_preferences_json(&json)
        .await?;
    sync_auto_lightweight(&app, &result.settings);
    Ok(result)
}

/// 枚举系统可用字体族名（去重、按不分大小写升序排序）。
#[tauri::command(rename_all = "snake_case")]
pub async fn get_system_fonts(
    services: State<'_, AppServices>,
) -> Result<Vec<String>, SettingsServiceError> {
    settings_service(&services).system_fonts().await
}

/// 设置变了以后同步给桌面端：自动轻量模式、托盘菜单的语言。
fn sync_auto_lightweight(app: &AppHandle, settings: &AppPreferences) {
    app.state::<AutoLightweightState>()
        .configure(settings.auto_lightweight_minutes);
    tray::schedule_auto_lightweight(app);
    tray::set_language(app, &settings.language);
}
