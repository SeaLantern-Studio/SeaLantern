//! 服务器自动任务 Tauri 命令。

use chrono::{DateTime, Utc};
use sealantern_application::port::{AutomationService, DequeueTarget};
use sealantern_application::services::AppServices;
use sealantern_contract::AutomationServiceError;
use sealantern_contract::automation::{
    AutomationFileProblem, AutomationLogFormat, AutomationPlannedRun, AutomationRun,
    AutomationRunPage, AutomationSettings, AutomationTask, AutomationTaskDraft, ConditionGroup,
    ConditionTextParse, DraftInspection, LogPart, PageCursor, PatternTest, RunNowOutcome,
    SkippedTrigger, SkippedTriggerPage,
};
use tauri::State;

type Result<T> = std::result::Result<T, AutomationServiceError>;

/// 列出某服务器的自动任务，按创建顺序。
#[tauri::command(rename_all = "snake_case")]
pub async fn list_automation_tasks(
    services: State<'_, AppServices>,
    server_id: String,
) -> Result<Vec<AutomationTask>> {
    services.automation().list(&server_id).await
}

/// 某服务器读不出来、不会运行的任务文件。
#[tauri::command(rename_all = "snake_case")]
pub async fn list_automation_file_problems(
    services: State<'_, AppServices>,
    server_id: String,
) -> Result<Vec<AutomationFileProblem>> {
    services.automation().file_problems(&server_id).await
}

/// 取一个自动任务。
#[tauri::command(rename_all = "snake_case")]
pub async fn get_automation_task(
    services: State<'_, AppServices>,
    server_id: String,
    task_id: String,
) -> Result<Option<AutomationTask>> {
    services.automation().get(&server_id, &task_id).await
}

/// 新建自动任务。
#[tauri::command(rename_all = "snake_case")]
pub async fn create_automation_task(
    services: State<'_, AppServices>,
    draft: AutomationTaskDraft,
) -> Result<AutomationTask> {
    services.automation().create(draft).await
}

/// 修改自动任务。
#[tauri::command(rename_all = "snake_case")]
pub async fn update_automation_task(
    services: State<'_, AppServices>,
    server_id: String,
    task_id: String,
    draft: AutomationTaskDraft,
    revision: Option<String>,
) -> Result<AutomationTask> {
    services
        .automation()
        .update(&server_id, &task_id, draft, revision.as_deref())
        .await
}

/// 删除自动任务，记录保留。
#[tauri::command(rename_all = "snake_case")]
pub async fn delete_automation_task(
    services: State<'_, AppServices>,
    server_id: String,
    task_id: String,
    revision: Option<String>,
) -> Result<()> {
    services
        .automation()
        .delete(&server_id, &task_id, revision.as_deref())
        .await
}

/// 启用或停用自动任务。
#[tauri::command(rename_all = "snake_case")]
pub async fn set_automation_task_enabled(
    services: State<'_, AppServices>,
    server_id: String,
    task_id: String,
    enabled: bool,
) -> Result<AutomationTask> {
    services
        .automation()
        .set_enabled(&server_id, &task_id, enabled)
        .await
}

/// 立即执行；正在执行时排队。
#[tauri::command(rename_all = "snake_case")]
pub async fn run_automation_task(
    services: State<'_, AppServices>,
    server_id: String,
    task_id: String,
) -> Result<RunNowOutcome> {
    services.automation().run_now(&server_id, &task_id).await
}

/// 取消正在执行的 `run_id` 这一次；正在执行的已经不是它时什么都不做。
#[tauri::command(rename_all = "snake_case")]
pub async fn cancel_automation_run(
    services: State<'_, AppServices>,
    server_id: String,
    task_id: String,
    run_id: String,
) -> Result<()> {
    services
        .automation()
        .cancel(&server_id, &task_id, &run_id)
        .await
}

/// 正在执行的一次和排队中的几次。
#[tauri::command(rename_all = "snake_case")]
pub async fn list_automation_active_runs(
    services: State<'_, AppServices>,
    server_id: String,
    task_id: String,
) -> Result<Vec<AutomationRun>> {
    services
        .automation()
        .active_runs(&server_id, &task_id)
        .await
}

/// 把排队中的执行移出队列；不传 `run_ids` 时全部移出。
#[tauri::command(rename_all = "snake_case")]
pub async fn dequeue_automation_runs(
    services: State<'_, AppServices>,
    server_id: String,
    task_id: String,
    run_ids: Option<Vec<String>>,
) -> Result<()> {
    let target = run_ids.map_or(DequeueTarget::All, DequeueTarget::Runs);
    services
        .automation()
        .dequeue(&server_id, &task_id, target)
        .await
}

/// 看过未执行列表后清零未执行次数。
#[tauri::command(rename_all = "snake_case")]
pub async fn mark_automation_skipped_seen(
    services: State<'_, AppServices>,
    server_id: String,
    task_id: String,
) -> Result<()> {
    services
        .automation()
        .mark_skipped_seen(&server_id, &task_id)
        .await
}

/// 某服务器在时间区间内开始的执行。
#[tauri::command(rename_all = "snake_case")]
pub async fn list_automation_runs(
    services: State<'_, AppServices>,
    server_id: String,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<Vec<AutomationRun>> {
    services.automation().runs(&server_id, from, to).await
}

/// 某个任务的执行记录，从新到旧分页；`before`、`before_id` 是上一页最后一条的开始时间和编号。
#[tauri::command(rename_all = "snake_case")]
pub async fn list_automation_task_runs(
    services: State<'_, AppServices>,
    server_id: String,
    task_id: String,
    before: Option<DateTime<Utc>>,
    before_id: Option<String>,
    limit: u32,
) -> Result<AutomationRunPage> {
    services
        .automation()
        .task_runs(&server_id, &task_id, PageCursor::from_parts(before, before_id), limit)
        .await
}

/// 按编号取一次执行。
#[tauri::command(rename_all = "snake_case")]
pub async fn get_automation_run(
    services: State<'_, AppServices>,
    server_id: String,
    run_id: String,
) -> Result<Option<AutomationRun>> {
    services.automation().get_run(&server_id, &run_id).await
}

/// 某个任务没执行的触发，从新到旧分页；`before`、`before_id` 是上一页最后一条的时间和编号。
#[tauri::command(rename_all = "snake_case")]
pub async fn list_automation_skipped(
    services: State<'_, AppServices>,
    server_id: String,
    task_id: String,
    before: Option<DateTime<Utc>>,
    before_id: Option<String>,
    limit: u32,
) -> Result<SkippedTriggerPage> {
    services
        .automation()
        .skipped_triggers(&server_id, &task_id, PageCursor::from_parts(before, before_id), limit)
        .await
}

/// 某服务器在时间区间内没执行的触发。
#[tauri::command(rename_all = "snake_case")]
pub async fn list_automation_skipped_between(
    services: State<'_, AppServices>,
    server_id: String,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<Vec<SkippedTrigger>> {
    services
        .automation()
        .skipped_between(&server_id, from, to)
        .await
}

/// 某服务器在时间区间内计划执行的时间点（日程用）。
#[tauri::command(rename_all = "snake_case")]
pub async fn list_automation_planned_between(
    services: State<'_, AppServices>,
    server_id: String,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<Vec<AutomationPlannedRun>> {
    services
        .automation()
        .planned_between(&server_id, from, to)
        .await
}

/// 某服务器的日志格式认得怎么样（编辑页提示和规则测试用）。
#[tauri::command(rename_all = "snake_case")]
pub async fn get_automation_log_format(
    services: State<'_, AppServices>,
    server_id: String,
) -> Result<AutomationLogFormat> {
    services.automation().log_format(&server_id).await
}

/// 改某服务器手动填写的日志前缀；为空改回自动识别。
#[tauri::command(rename_all = "snake_case")]
pub async fn set_automation_log_prefix(
    services: State<'_, AppServices>,
    server_id: String,
    prefix: Option<String>,
) -> Result<AutomationLogFormat> {
    services
        .automation()
        .set_log_prefix(&server_id, prefix)
        .await
}

/// 试一个还没保存的日志前缀。
#[tauri::command(rename_all = "snake_case")]
pub async fn test_automation_log_prefix(
    services: State<'_, AppServices>,
    prefix: String,
    lines: Vec<String>,
) -> Result<PatternTest> {
    Ok(services.automation().test_log_prefix(&prefix, lines))
}

/// 编辑页查询任务内容：所有问题、下次执行时间预览、会提前开始监听的监听步骤。
#[tauri::command(rename_all = "snake_case")]
pub async fn inspect_automation_draft(
    services: State<'_, AppServices>,
    draft: AutomationTaskDraft,
) -> Result<DraftInspection> {
    Ok(services.automation().inspect_draft(&draft))
}

/// 新任务的默认执行规则（新建任务时填进表单）。
#[tauri::command(rename_all = "snake_case")]
pub async fn get_automation_default_settings() -> Result<AutomationSettings> {
    Ok(AutomationSettings::default())
}

/// 条件树写成表达式并排好格式。
#[tauri::command(rename_all = "snake_case")]
pub async fn format_automation_condition(
    services: State<'_, AppServices>,
    condition: ConditionGroup,
) -> Result<String> {
    Ok(services.automation().format_condition(&condition))
}

/// 表达式解析成条件树，写错时给出位置。
#[tauri::command(rename_all = "snake_case")]
pub async fn parse_automation_condition(
    services: State<'_, AppServices>,
    text: String,
) -> Result<ConditionTextParse> {
    Ok(services.automation().parse_condition(&text))
}

/// 用执行时相同的引擎和这台服务器的前缀测试一条自定义规则。
#[tauri::command(rename_all = "snake_case")]
pub async fn test_automation_pattern(
    services: State<'_, AppServices>,
    server_id: String,
    part: LogPart,
    pattern: String,
    lines: Vec<String>,
) -> Result<PatternTest> {
    services
        .automation()
        .test_pattern(&server_id, part, &pattern, lines)
        .await
}
