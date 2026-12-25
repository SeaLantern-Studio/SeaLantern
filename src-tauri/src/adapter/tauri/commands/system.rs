//! 系统资源信息 Tauri 命令。
//!
//! 前端通过 `invoke` 调用这些命令，命令内部经应用装配层拿到
//! [`CoreSystemService`](sealantern_application::service::CoreSystemService)
//! 采集系统资源快照、订阅资源占用。
//!
//! 错误统一为接口契约错误 [`SystemServiceError`]，可序列化回前端，
//! 不携带底层敏感细节。

use std::sync::Arc;

use sealantern_application::port::SystemService;
use sealantern_application::service::CoreSystemService;
use sealantern_application::services::AppServices;
use sealantern_contract::SystemServiceError;
use sealantern_contract::system::{Ipv6TestResult, SystemSnapshot};
use sealantern_core::instance::InstanceId;
use tauri::State;

use crate::adapter::tauri::events::ResourceWatches;

/// 获取宿主注入的系统资源信息服务句柄。
fn system_service(services: &AppServices) -> Arc<CoreSystemService> {
    services.system().clone()
}

/// 采集整机系统资源快照。
#[tauri::command(rename_all = "snake_case")]
pub async fn get_system_snapshot(
    services: State<'_, AppServices>,
) -> Result<SystemSnapshot, SystemServiceError> {
    let service = system_service(&services);
    service.system_snapshot().await
}

/// 获取默认运行路径。
#[tauri::command(rename_all = "snake_case")]
pub async fn get_default_run_path(
    services: State<'_, AppServices>,
) -> Result<String, SystemServiceError> {
    let service = system_service(&services);
    service.default_run_path().await
}

/// 获取临时下载目录（主资源目录下的 `temp/`）。
///
/// 与 `get_default_run_path` 分离：临时文件不应进入 `instances/` 容器，
/// 否则会被实例发现层标记为缺失 `sl.json` 的问题目录。
#[tauri::command(rename_all = "snake_case")]
pub async fn get_temp_download_dir(
    services: State<'_, AppServices>,
) -> Result<String, SystemServiceError> {
    let service = system_service(&services);
    service.temp_download_dir().await
}

/// 测试本机是否具备 IPv6 连通性。
#[tauri::command(rename_all = "snake_case")]
pub async fn test_ipv6_connectivity(
    services: State<'_, AppServices>,
) -> Result<Ipv6TestResult, SystemServiceError> {
    let service = system_service(&services);
    service.test_ipv6_connectivity().await
}

/// 开始看资源占用，结果通过 `resource-sample` 事件推送。`instance_id` 为空时只看整台电脑。
///
/// 返回的编号用来结束，见 [`unwatch_resources`]。
#[tauri::command(rename_all = "snake_case")]
pub async fn watch_resources(
    services: State<'_, AppServices>,
    watches: State<'_, ResourceWatches>,
    instance_id: Option<String>,
) -> Result<u64, SystemServiceError> {
    let server = instance_id
        .map(InstanceId::new)
        .transpose()
        .map_err(|_| SystemServiceError::PathNotFound)?;
    Ok(watches.add(services.resources().watch(server)))
}

/// 不再看资源占用。
#[tauri::command(rename_all = "snake_case")]
pub async fn unwatch_resources(
    watches: State<'_, ResourceWatches>,
    watch_id: u64,
) -> Result<(), SystemServiceError> {
    watches.remove(watch_id);
    Ok(())
}
