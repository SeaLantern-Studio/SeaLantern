//! 下载任务管理 REST handler。
//!
//! 提供下载任务创建、查询、取消与清除接口，薄转发到
//! [`CoreDownloadService`](sealantern_application::service::CoreDownloadService)
//! 并收敛错误为 [`HttpError`](super::super::error::HttpError)。

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;

use sealantern_application::port::DownloadService;
use sealantern_contract::download::{DownloadConflictPolicy, DownloadRequest, DownloadTaskInfo};

use super::super::error::HttpError;
use super::super::state::AppState;

/// 创建下载任务请求体（snake_case 与后端契约一致）。
#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct CreateDownloadBody {
    url: String,
    save_path: String,
    /// 这个任务的连接数上限；省略时用设置里的单任务连接数。
    #[serde(default)]
    thread_count: Option<usize>,
    /// 目标路径冲突时的处理方式（必填）。
    on_conflict: DownloadConflictPolicy,
    /// 发起方标识（必填），如 `download_view.file`。
    origin: String,
    /// 文件的 sha256；省略时不校验。
    #[serde(default)]
    sha256: Option<String>,
}

/// `POST /api/downloads` — 创建下载任务，返回任务信息。
pub async fn create_download(
    State(state): State<AppState>,
    Json(body): Json<CreateDownloadBody>,
) -> Result<Json<DownloadTaskInfo>, HttpError> {
    let id = state
        .download()
        .create(DownloadRequest {
            url: body.url,
            save_path: body.save_path,
            thread_count: body.thread_count,
            on_conflict: body.on_conflict,
            origin: body.origin,
            sha256: body.sha256,
        })
        .await
        .map_err(HttpError::from)?;
    state
        .download()
        .poll(&id)
        .await?
        .ok_or(HttpError::from(sealantern_contract::DownloadServiceError::TaskNotFound))
        .map(Json)
}

/// `GET /api/downloads/{id}` — 查询下载任务进度。
pub async fn query_download(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<DownloadTaskInfo>, HttpError> {
    state
        .download()
        .poll(&id)
        .await?
        .ok_or(HttpError::from(sealantern_contract::DownloadServiceError::TaskNotFound))
        .map(Json)
}

/// 任务列表的查询参数。
#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ListDownloadsQuery {
    /// 发起方标识；省略时返回全部任务。
    #[serde(default)]
    origin: Option<String>,
}

/// `GET /api/downloads` — 查询下载任务列表，从新到旧排，包括已结束、还没清除
/// 的任务；`?origin=` 只返回这个发起方标识的任务。
pub async fn list_downloads(
    State(state): State<AppState>,
    Query(query): Query<ListDownloadsQuery>,
) -> Result<Json<Vec<DownloadTaskInfo>>, HttpError> {
    state
        .download()
        .list(query.origin.as_deref())
        .await
        .map(Json)
        .map_err(HttpError::from)
}

/// `POST /api/downloads/{id}/clear` — 从列表里删掉一个已结束的下载任务，不动
/// 磁盘上的文件；还没结束的任务要先取消。
pub async fn clear_download(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, HttpError> {
    state.download().clear(&id).await.map_err(HttpError::from)?;
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /api/downloads/{id}` — 取消下载任务，返回任务最终的信息（来不及
/// 取消时是已完成或失败的任务）。
pub async fn cancel_download(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<DownloadTaskInfo>, HttpError> {
    state
        .download()
        .cancel(&id)
        .await
        .map(Json)
        .map_err(HttpError::from)
}
