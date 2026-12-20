//! 服务器自动任务 REST handler。参数和返回值与 Tauri 命令一致。
//!
//! 只有请求和回应，没有推送：页面提醒和任务状态变化网页模式收不到，列表靠定时刷新
//! （等上游 #1052 的推送通道）。

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use serde::Deserialize;

use sealantern_application::port::{AutomationService, DequeueTarget};
use sealantern_contract::automation::{
    AutomationFileProblem, AutomationLogFormat, AutomationPlannedRun, AutomationRun,
    AutomationRunPage, AutomationSettings, AutomationTask, AutomationTaskDraft, ConditionGroup,
    ConditionTextParse, DraftInspection, LogPart, PageCursor, PatternTest, RunNowOutcome,
    SkippedTrigger, SkippedTriggerPage,
};

use super::super::error::HttpError;
use super::super::state::AppState;

type Result<T> = std::result::Result<T, HttpError>;

/// 启停请求体。
#[derive(Debug, Deserialize)]
pub struct SetEnabledRequest {
    pub enabled: bool,
}

/// 移出队列请求体；不传 `run_ids` 时全部移出。
#[derive(Debug, Deserialize)]
pub struct DequeueRequest {
    #[serde(default)]
    pub run_ids: Option<Vec<String>>,
}

/// 时间区间查询。
#[derive(Debug, Deserialize)]
pub struct RangeQuery {
    pub from: DateTime<Utc>,
    pub to: DateTime<Utc>,
}

/// 分页查询：`before`、`before_id` 是上一页最后一条的时间和编号，第一页都不传。
#[derive(Debug, Deserialize)]
pub struct PageQuery {
    #[serde(default)]
    pub before: Option<DateTime<Utc>>,
    #[serde(default)]
    pub before_id: Option<String>,
    pub limit: u32,
}

impl PageQuery {
    fn cursor(&self) -> Option<PageCursor> {
        PageCursor::from_parts(self.before, self.before_id.clone())
    }
}

/// `GET /api/instances/{server_id}/automation-tasks`
pub async fn automation_tasks(
    State(state): State<AppState>,
    Path(server_id): Path<String>,
) -> Result<Json<Vec<AutomationTask>>> {
    Ok(Json(state.automation().list(&server_id).await?))
}

/// `GET /api/instances/{server_id}/automation-tasks/{task_id}`
pub async fn automation_task(
    State(state): State<AppState>,
    Path((server_id, task_id)): Path<(String, String)>,
) -> Result<Json<Option<AutomationTask>>> {
    Ok(Json(state.automation().get(&server_id, &task_id).await?))
}

/// `POST /api/automation-tasks`
pub async fn create_automation_task(
    State(state): State<AppState>,
    Json(draft): Json<AutomationTaskDraft>,
) -> Result<(StatusCode, Json<AutomationTask>)> {
    Ok((StatusCode::CREATED, Json(state.automation().create(draft).await?)))
}

/// 保存、删除时带上的版本号（打开编辑页、确认删除时任务的 `revision`）。
#[derive(Debug, Deserialize)]
pub struct RevisionQuery {
    #[serde(default)]
    pub revision: Option<String>,
}

/// `PUT /api/instances/{server_id}/automation-tasks/{task_id}?revision=`
pub async fn update_automation_task(
    State(state): State<AppState>,
    Path((server_id, task_id)): Path<(String, String)>,
    Query(query): Query<RevisionQuery>,
    Json(draft): Json<AutomationTaskDraft>,
) -> Result<Json<AutomationTask>> {
    Ok(Json(
        state
            .automation()
            .update(&server_id, &task_id, draft, query.revision.as_deref())
            .await?,
    ))
}

/// `GET /api/instances/{server_id}/automation-file-problems`
pub async fn automation_file_problems(
    State(state): State<AppState>,
    Path(server_id): Path<String>,
) -> Result<Json<Vec<AutomationFileProblem>>> {
    Ok(Json(state.automation().file_problems(&server_id).await?))
}

/// `DELETE /api/instances/{server_id}/automation-tasks/{task_id}?revision=`
pub async fn delete_automation_task(
    State(state): State<AppState>,
    Path((server_id, task_id)): Path<(String, String)>,
    Query(query): Query<RevisionQuery>,
) -> Result<StatusCode> {
    state
        .automation()
        .delete(&server_id, &task_id, query.revision.as_deref())
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `PUT /api/instances/{server_id}/automation-tasks/{task_id}/enabled`
pub async fn set_automation_task_enabled(
    State(state): State<AppState>,
    Path((server_id, task_id)): Path<(String, String)>,
    Json(request): Json<SetEnabledRequest>,
) -> Result<Json<AutomationTask>> {
    Ok(Json(
        state
            .automation()
            .set_enabled(&server_id, &task_id, request.enabled)
            .await?,
    ))
}

/// `POST /api/instances/{server_id}/automation-tasks/{task_id}/run`
pub async fn run_automation_task(
    State(state): State<AppState>,
    Path((server_id, task_id)): Path<(String, String)>,
) -> Result<Json<RunNowOutcome>> {
    Ok(Json(state.automation().run_now(&server_id, &task_id).await?))
}

/// `POST /api/instances/{server_id}/automation-tasks/{task_id}/runs/{run_id}/cancel`
pub async fn cancel_automation_run(
    State(state): State<AppState>,
    Path((server_id, task_id, run_id)): Path<(String, String, String)>,
) -> Result<StatusCode> {
    state
        .automation()
        .cancel(&server_id, &task_id, &run_id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/instances/{server_id}/automation-tasks/{task_id}/active-runs`
pub async fn automation_active_runs(
    State(state): State<AppState>,
    Path((server_id, task_id)): Path<(String, String)>,
) -> Result<Json<Vec<AutomationRun>>> {
    Ok(Json(state.automation().active_runs(&server_id, &task_id).await?))
}

/// `POST /api/instances/{server_id}/automation-tasks/{task_id}/dequeue`
pub async fn dequeue_automation_runs(
    State(state): State<AppState>,
    Path((server_id, task_id)): Path<(String, String)>,
    Json(request): Json<DequeueRequest>,
) -> Result<StatusCode> {
    let target = request
        .run_ids
        .map_or(DequeueTarget::All, DequeueTarget::Runs);
    state
        .automation()
        .dequeue(&server_id, &task_id, target)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/instances/{server_id}/automation-tasks/{task_id}/skipped-seen`
pub async fn mark_automation_skipped_seen(
    State(state): State<AppState>,
    Path((server_id, task_id)): Path<(String, String)>,
) -> Result<StatusCode> {
    state
        .automation()
        .mark_skipped_seen(&server_id, &task_id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/instances/{server_id}/automation-runs?from=&to=`
pub async fn automation_runs(
    State(state): State<AppState>,
    Path(server_id): Path<String>,
    Query(range): Query<RangeQuery>,
) -> Result<Json<Vec<AutomationRun>>> {
    Ok(Json(
        state
            .automation()
            .runs(&server_id, range.from, range.to)
            .await?,
    ))
}

/// `GET /api/instances/{server_id}/automation-runs/{run_id}`
pub async fn automation_run(
    State(state): State<AppState>,
    Path((server_id, run_id)): Path<(String, String)>,
) -> Result<Json<Option<AutomationRun>>> {
    Ok(Json(state.automation().get_run(&server_id, &run_id).await?))
}

/// `GET /api/instances/{server_id}/automation-tasks/{task_id}/runs?before=&before_id=&limit=`
pub async fn automation_task_runs(
    State(state): State<AppState>,
    Path((server_id, task_id)): Path<(String, String)>,
    Query(page): Query<PageQuery>,
) -> Result<Json<AutomationRunPage>> {
    Ok(Json(
        state
            .automation()
            .task_runs(&server_id, &task_id, page.cursor(), page.limit)
            .await?,
    ))
}

/// `GET /api/instances/{server_id}/automation-tasks/{task_id}/skipped?before=&before_id=&limit=`
pub async fn automation_skipped(
    State(state): State<AppState>,
    Path((server_id, task_id)): Path<(String, String)>,
    Query(page): Query<PageQuery>,
) -> Result<Json<SkippedTriggerPage>> {
    Ok(Json(
        state
            .automation()
            .skipped_triggers(&server_id, &task_id, page.cursor(), page.limit)
            .await?,
    ))
}

/// `GET /api/instances/{server_id}/automation-skipped?from=&to=`
pub async fn automation_skipped_between(
    State(state): State<AppState>,
    Path(server_id): Path<String>,
    Query(range): Query<RangeQuery>,
) -> Result<Json<Vec<SkippedTrigger>>> {
    Ok(Json(
        state
            .automation()
            .skipped_between(&server_id, range.from, range.to)
            .await?,
    ))
}

/// `GET /api/instances/{server_id}/automation-planned?from=&to=`
pub async fn automation_planned_between(
    State(state): State<AppState>,
    Path(server_id): Path<String>,
    Query(range): Query<RangeQuery>,
) -> Result<Json<Vec<AutomationPlannedRun>>> {
    Ok(Json(
        state
            .automation()
            .planned_between(&server_id, range.from, range.to)
            .await?,
    ))
}

/// `GET /api/instances/{server_id}/automation-log-format`
pub async fn automation_log_format(
    State(state): State<AppState>,
    Path(server_id): Path<String>,
) -> Result<Json<AutomationLogFormat>> {
    Ok(Json(state.automation().log_format(&server_id).await?))
}

/// 改日志前缀请求体。
#[derive(Debug, Deserialize)]
pub struct LogPrefixRequest {
    pub prefix: Option<String>,
}

/// `PUT /api/instances/{server_id}/automation-log-prefix`：改手动填写的日志前缀，为空改回自动识别。
pub async fn set_automation_log_prefix(
    State(state): State<AppState>,
    Path(server_id): Path<String>,
    Json(request): Json<LogPrefixRequest>,
) -> Result<Json<AutomationLogFormat>> {
    Ok(Json(
        state
            .automation()
            .set_log_prefix(&server_id, request.prefix)
            .await?,
    ))
}

/// 试日志前缀请求体。
#[derive(Debug, Deserialize)]
pub struct LogPrefixTestRequest {
    pub prefix: String,
    pub lines: Vec<String>,
}

/// `POST /api/automation-log-prefix-test`：试一个还没保存的日志前缀。
pub async fn test_automation_log_prefix(
    State(state): State<AppState>,
    Json(request): Json<LogPrefixTestRequest>,
) -> Json<PatternTest> {
    Json(
        state
            .automation()
            .test_log_prefix(&request.prefix, request.lines),
    )
}

/// `POST /api/automation-draft-inspect`：编辑页查询任务内容（所有问题、下次执行时间预览、
/// 会提前开始监听的监听步骤）。请求体是任务内容本身。
pub async fn inspect_automation_draft(
    State(state): State<AppState>,
    Json(draft): Json<AutomationTaskDraft>,
) -> Json<DraftInspection> {
    Json(state.automation().inspect_draft(&draft))
}

/// 格式化条件请求体。
#[derive(Debug, Deserialize)]
pub struct ConditionFormatRequest {
    pub condition: ConditionGroup,
}

/// `GET /api/automation-default-settings`：新任务的默认执行规则。
pub async fn get_automation_default_settings() -> Json<AutomationSettings> {
    Json(AutomationSettings::default())
}

/// `POST /api/automation-condition-format`：条件树写成表达式并排好格式。
pub async fn format_automation_condition(
    State(state): State<AppState>,
    Json(request): Json<ConditionFormatRequest>,
) -> Json<String> {
    Json(state.automation().format_condition(&request.condition))
}

/// 解析条件请求体。
#[derive(Debug, Deserialize)]
pub struct ConditionParseRequest {
    pub text: String,
}

/// `POST /api/automation-condition-parse`：表达式解析成条件树，写错时给出位置。
pub async fn parse_automation_condition(
    State(state): State<AppState>,
    Json(request): Json<ConditionParseRequest>,
) -> Json<ConditionTextParse> {
    Json(state.automation().parse_condition(&request.text))
}

#[derive(Debug, Deserialize)]
pub struct PatternTestRequest {
    /// 这个正则匹配一行日志的哪一段。
    pub part: LogPart,
    pub pattern: String,
    /// 和 Tauri 命令一样必填（前端总会带上，没有日志时是空数组）。
    pub lines: Vec<String>,
}

/// `POST /api/instances/{server_id}/automation-pattern-test`
pub async fn test_automation_pattern(
    State(state): State<AppState>,
    Path(server_id): Path<String>,
    Json(request): Json<PatternTestRequest>,
) -> Result<Json<PatternTest>> {
    Ok(Json(
        state
            .automation()
            .test_pattern(&server_id, request.part, &request.pattern, request.lines)
            .await?,
    ))
}
