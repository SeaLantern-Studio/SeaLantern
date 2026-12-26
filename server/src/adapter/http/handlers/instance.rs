//! 实例管理 REST handler。
//!
//! 提供实例的查询与 CRUD 接口，薄转发到
//! [`CoreInstanceService`](sealantern_application::service::CoreInstanceService)
//! 并收敛错误为 [`HttpError`](super::super::error::HttpError)。

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;

use sealantern_application::port::{InstanceDiscoveryView, InstanceService};
use sealantern_contract::instance::{TrustDraft, TrustInspection, TrustRequest};
use sealantern_core::instance::{Instance, InstanceId, InstanceSpec};
use sealantern_core::provisioning::ImportExistingServerRequest;

use super::super::error::HttpError;
use super::super::state::AppState;

/// 信任请求体。
///
/// `apply` 缺省表示保留原配置、只登记信任。实例 id 由路径给出，请求体不再重复。
#[derive(Debug, serde::Deserialize)]
pub struct TrustRequestBody {
    /// 用户确认后要写入的配置。
    #[serde(default)]
    pub apply: Option<TrustDraft>,
}

/// PATCH 重命名请求体。
#[derive(Debug, serde::Deserialize)]
pub struct RenameRequest {
    /// 新的实例名称。
    pub name: String,
}

/// 更新目录路径请求体。
#[derive(Debug, serde::Deserialize)]
pub struct UpdatePathRequest {
    /// 新的实例目录路径。
    pub path: String,
}

/// 忽略名单请求体。
#[derive(Debug, serde::Deserialize)]
pub struct IgnoreDirRequest {
    /// 要忽略 / 恢复提示的目录路径。
    pub path: String,
}

/// 附加扫描目录请求体。
#[derive(Debug, serde::Deserialize)]
pub struct ExtraDirRequest {
    /// 要登记或移除的目录路径。
    pub path: String,
}

/// `GET /api/instances` — 列出全部实例。
pub async fn list_instances(
    State(state): State<AppState>,
) -> Result<Json<Vec<Instance>>, HttpError> {
    state
        .instance()
        .list()
        .await
        .map(Json)
        .map_err(HttpError::from)
}

/// `GET /api/instances/discovery` — 实例发现视图。
///
/// 返回已信任实例、待处理实例、发现问题与孤儿信任记录，供前端做
/// 「已管理 / 待处理 / 有问题」三态展示。
pub async fn discover_instances(
    State(state): State<AppState>,
) -> Result<Json<InstanceDiscoveryView>, HttpError> {
    state
        .instance()
        .discovery()
        .await
        .map(Json)
        .map_err(HttpError::from)
}

/// `POST /api/instances` — 创建新实例。
pub async fn create_instance(
    State(state): State<AppState>,
    Json(spec): Json<InstanceSpec>,
) -> Result<(StatusCode, Json<Instance>), HttpError> {
    let instance = state.instance().create(spec).await?;
    Ok((StatusCode::CREATED, Json(instance)))
}

/// `GET /api/instances/{id}` — 按 ID 查找实例。
pub async fn get_instance(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Instance>, HttpError> {
    let id = parse_id(&id)?;
    let instance = state
        .instance()
        .find(&id)
        .await?
        .ok_or(sealantern_contract::InstanceServiceError::InstanceNotFound)?;
    Ok(Json(instance))
}

/// `DELETE /api/instances/{id}` — 删除实例；不存在时返回 404。
pub async fn delete_instance(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, HttpError> {
    let id = parse_id(&id)?;
    state.instance().delete(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `PATCH /api/instances/{id}` — 重命名实例。
pub async fn rename_instance(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<RenameRequest>,
) -> Result<Json<Instance>, HttpError> {
    let id = parse_id(&id)?;
    state.instance().rename(&id, &request.name).await?;
    let instance = state
        .instance()
        .find(&id)
        .await?
        .ok_or(sealantern_contract::InstanceServiceError::InstanceNotFound)?;
    Ok(Json(instance))
}

/// `PUT /api/instances/{id}/path` — 更新实例目录路径。
pub async fn update_instance_path(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<UpdatePathRequest>,
) -> Result<Json<Instance>, HttpError> {
    let id = parse_id(&id)?;
    state.instance().update_path(&id, &request.path).await?;
    let instance = state
        .instance()
        .find(&id)
        .await?
        .ok_or(sealantern_contract::InstanceServiceError::InstanceNotFound)?;
    Ok(Json(instance))
}

/// 解析路径参数中的实例 ID，非法输入视为客户端错误。
fn parse_id(raw: &str) -> Result<InstanceId, HttpError> {
    InstanceId::new(raw.to_owned())
        .map_err(|_| HttpError::bad_request("invalid_instance_id", "invalid instance id"))
}

/// `GET /api/instances/{id}/trust` — 信任前的只读预检。
///
/// 返回配置草案、目录实际内容与逐项检查结果；不写 `sl.json`，不改名单。
pub async fn inspect_trust(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<TrustInspection>, HttpError> {
    let id = parse_id(&id)?;
    state
        .instance()
        .inspect_trust(&id)
        .await
        .map(Json)
        .map_err(HttpError::from)
}

/// `POST /api/instances/{id}/trust` — 把实例登记为受信任。幂等。
///
/// 请求体可省略：缺省表示保留原配置，只登记信任（与引入预检前的行为一致）。
pub async fn trust_instance(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Option<Json<TrustRequestBody>>,
) -> Result<StatusCode, HttpError> {
    let id = parse_id(&id)?;
    let request = TrustRequest {
        id: id.as_str().to_string(),
        apply: body.and_then(|Json(body)| body.apply),
    };
    state.instance().trust(request).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/instances/{id}/untrust` — 撤销实例的信任登记。幂等。
pub async fn untrust_instance(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, HttpError> {
    let id = parse_id(&id)?;
    state.instance().untrust(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/instance-registry/ignored-dirs` — 把目录加入忽略名单。幂等。
///
/// 目录不必是有效实例，故路径放在请求体而非路径参数（避免路径分量转义歧义）。
pub async fn ignore_instance_dir(
    State(state): State<AppState>,
    Json(request): Json<IgnoreDirRequest>,
) -> Result<StatusCode, HttpError> {
    state.instance().ignore_dir(&request.path).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /api/instance-registry/ignored-dirs` — 把目录移出忽略名单。幂等。
pub async fn unignore_instance_dir(
    State(state): State<AppState>,
    Json(request): Json<IgnoreDirRequest>,
) -> Result<StatusCode, HttpError> {
    state.instance().unignore_dir(&request.path).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/instance-registry/extra-dirs` — 添加附加扫描目录。
pub async fn add_extra_instance_dir(
    State(state): State<AppState>,
    Json(request): Json<ExtraDirRequest>,
) -> Result<StatusCode, HttpError> {
    state.instance().add_extra_dir(&request.path).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /api/instance-registry/extra-dirs` — 移除附加扫描目录登记。
pub async fn remove_extra_instance_dir(
    State(state): State<AppState>,
    Json(request): Json<ExtraDirRequest>,
) -> Result<StatusCode, HttpError> {
    state.instance().remove_extra_dir(&request.path).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// 重新分配实例 id 请求体。
///
/// `new_id` 缺省（或空）时由服务层生成 v4 UUID。
#[derive(Debug, serde::Deserialize)]
pub struct ReassignIdRequest {
    /// 目标实例所在目录。
    pub dir: String,
    /// 新的实例 id；缺省时自动生成。
    #[serde(default)]
    pub new_id: Option<String>,
}

/// `POST /api/instance-registry/reassign-id` — 按目录为实例重新分配 id。幂等。
pub async fn reassign_instance_id(
    State(state): State<AppState>,
    Json(request): Json<ReassignIdRequest>,
) -> Result<StatusCode, HttpError> {
    state
        .instance()
        .reassign_id(&request.dir, request.new_id.as_deref())
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/instances/import-existing` — 导入已有服务器目录。
///
/// 校验、去重、检查与规格构建均由 `CoreInstanceService::import_existing_server`
/// 在 service 层完成；本 handler 仅做参数转发与错误映射。导入实例直接引用原始
/// 目录（FR-5：不复制文件）。
pub async fn import_existing_instance(
    State(state): State<AppState>,
    Json(request): Json<ImportExistingServerRequest>,
) -> Result<(StatusCode, Json<Instance>), HttpError> {
    let instance = state.instance().import_existing_server(request).await?;
    Ok((StatusCode::CREATED, Json(instance)))
}
