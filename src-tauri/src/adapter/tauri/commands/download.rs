//! 下载任务管理 Tauri 命令。
//!
//! 参数/响应统一遵循 snake_case：命令参数显式声明 `rename_all = "snake_case"`；
//! 创建任务直接收契约的 [`DownloadRequest`]，字段同样是 snake_case。
use std::sync::Arc;

use sealantern_application::port::DownloadService;
use sealantern_application::service::CoreDownloadService;
use sealantern_application::services::AppServices;
use sealantern_contract::DownloadServiceError;
use sealantern_contract::download::{DownloadRequest, DownloadTaskInfo};
use tauri::State;

/// 获取宿主注入的下载任务管理服务句柄。
fn download_service(services: &AppServices) -> Arc<CoreDownloadService> {
    services.download().clone()
}

/// 创建下载任务，返回任务信息。
#[tauri::command(rename_all = "snake_case")]
pub async fn download_create(
    services: State<'_, AppServices>,
    request: DownloadRequest,
) -> Result<DownloadTaskInfo, DownloadServiceError> {
    let service = download_service(&services);
    let id = service.create(request).await?;
    service
        .poll(&id)
        .await?
        .ok_or(DownloadServiceError::TaskNotFound)
}

/// 查询下载任务进度。
#[tauri::command(rename_all = "snake_case")]
pub async fn download_query(
    services: State<'_, AppServices>,
    id: String,
) -> Result<DownloadTaskInfo, DownloadServiceError> {
    let service = download_service(&services);
    service
        .poll(&id)
        .await?
        .ok_or(DownloadServiceError::TaskNotFound)
}

/// 查询下载任务列表，从新到旧排，包括已结束、还没清除的任务；给了发起方
/// 标识时只返回这个标识的任务。
#[tauri::command(rename_all = "snake_case")]
pub async fn download_list(
    services: State<'_, AppServices>,
    origin: Option<String>,
) -> Result<Vec<DownloadTaskInfo>, DownloadServiceError> {
    download_service(&services).list(origin.as_deref()).await
}

/// 从列表里删掉一个已结束的下载任务，不动磁盘上的文件；还没结束的任务要先取消。
#[tauri::command(rename_all = "snake_case")]
pub async fn download_clear(
    services: State<'_, AppServices>,
    id: String,
) -> Result<(), DownloadServiceError> {
    download_service(&services).clear(&id).await
}

/// 取消下载任务，返回任务最终的信息（来不及取消时是已完成或失败的任务）。
/// 取消后任务留在列表里，要删掉用 `download_clear`。
#[tauri::command(rename_all = "snake_case")]
pub async fn download_cancel(
    services: State<'_, AppServices>,
    id: String,
) -> Result<DownloadTaskInfo, DownloadServiceError> {
    let service = download_service(&services);
    service.cancel(&id).await
}
