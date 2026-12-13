//! 下载任务管理 Tauri 命令。
//!
//! 参数/响应统一遵循 snake_case：命令参数与结构体 DTO 均显式声明
//! `rename_all = "snake_case"`，与后端契约模型保持一致。
use std::sync::Arc;

use serde::Deserialize;

use sealantern_application::port::DownloadService;
use sealantern_application::service::CoreDownloadService;
use sealantern_application::services::AppServices;
use sealantern_contract::DownloadServiceError;
use sealantern_contract::download::{DownloadConflictPolicy, DownloadRequest, DownloadTaskInfo};
use tauri::State;

/// 获取宿主注入的下载任务管理服务句柄。
fn download_service(services: &AppServices) -> Arc<CoreDownloadService> {
    services.download().clone()
}

/// 创建下载任务请求。
///
/// 前端以 snake_case 传参（`save_path`/`thread_count`），与命令层契约直接匹配。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct CreateDownloadRequest {
    /// 下载 URL。
    pub url: String,
    /// 本地保存路径。
    pub save_path: String,
    /// 这个任务的连接数上限；省略时用设置里的单任务连接数。
    #[serde(default)]
    pub thread_count: Option<usize>,
    /// 目标路径冲突时的处理方式（必填）。
    pub on_conflict: DownloadConflictPolicy,
    /// 发起方标识（必填），如 `download_view.file`。
    pub origin: String,
    /// 文件的 sha256；省略时不校验。
    #[serde(default)]
    pub sha256: Option<String>,
}

/// 创建下载任务，返回任务信息。
#[tauri::command(rename_all = "snake_case")]
pub async fn download_create(
    services: State<'_, AppServices>,
    request: CreateDownloadRequest,
) -> Result<DownloadTaskInfo, DownloadServiceError> {
    let service = download_service(&services);
    let id = service
        .create(DownloadRequest {
            url: request.url,
            save_path: request.save_path,
            thread_count: request.thread_count,
            on_conflict: request.on_conflict,
            origin: request.origin,
            sha256: request.sha256,
        })
        .await?;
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

/// 取消下载任务，返回任务最终的信息（来不及取消时是已完成或失败的任务）。
#[tauri::command(rename_all = "snake_case")]
pub async fn download_cancel(
    services: State<'_, AppServices>,
    id: String,
) -> Result<DownloadTaskInfo, DownloadServiceError> {
    let service = download_service(&services);
    service.cancel(&id).await
}
