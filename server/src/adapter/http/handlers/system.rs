//! 系统资源信息 REST handler。
//!
//! 提供系统资源快照、默认运行路径与服务器资源占用接口，薄转发到
//! [`CoreSystemService`](sealantern_application::service::CoreSystemService)
//! 并收敛错误为 [`HttpError`](super::super::error::HttpError)。

use axum::Json;
use axum::extract::{Query, State};

use sealantern_application::port::SystemService;
use sealantern_contract::system::{ResourceSample, SystemSnapshot};
use sealantern_core::instance::InstanceId;
use serde::Deserialize;

use super::super::error::HttpError;
use super::super::state::AppState;

/// `GET /api/system` — 采集整机系统资源快照。
pub async fn system_snapshot(
    State(state): State<AppState>,
) -> Result<Json<SystemSnapshot>, HttpError> {
    state
        .system()
        .system_snapshot()
        .await
        .map(Json)
        .map_err(HttpError::from)
}

/// `GET /api/system/default-run-path` — 获取默认运行路径。
pub async fn default_run_path(State(state): State<AppState>) -> Result<Json<String>, HttpError> {
    state
        .system()
        .default_run_path()
        .await
        .map(Json)
        .map_err(HttpError::from)
}

/// `GET /api/system/temp-download-dir` — 获取临时下载目录。
///
/// 与 `default-run-path` 分离：临时文件不应进入 `instances/` 容器，
/// 否则会被实例发现层标记为缺失 `sl.json` 的问题目录。
pub async fn temp_download_dir(State(state): State<AppState>) -> Result<Json<String>, HttpError> {
    state
        .system()
        .temp_download_dir()
        .await
        .map(Json)
        .map_err(HttpError::from)
}

/// 资源占用的查询参数。
#[derive(Debug, Deserialize)]
pub struct ResourceQuery {
    /// 同时看哪台服务器；缺省时只看整台电脑。
    pub server: Option<String>,
}

/// `GET /api/system/resources?server=` — 最近一次采样的资源占用。
pub async fn resources(
    State(state): State<AppState>,
    Query(query): Query<ResourceQuery>,
) -> Result<Json<ResourceSample>, HttpError> {
    let server = query
        .server
        .map(InstanceId::new)
        .transpose()
        .map_err(|_| HttpError::bad_request("invalid_instance_id", "invalid instance id"))?;
    let sample = state
        .resources()
        .current(server)
        .await
        .map_err(HttpError::from)?;
    Ok(Json(sample.as_ref().clone()))
}
