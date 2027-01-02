//! 服务器自动任务服务端口。

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sealantern_contract::AutomationServiceError;
use sealantern_contract::automation::{
    AutomationChanged, AutomationFileProblem, AutomationLogFormat, AutomationNotice,
    AutomationPlannedRun, AutomationRun, AutomationRunPage, AutomationTask, AutomationTaskDraft,
    ConditionGroup, ConditionTextParse, DraftInspection, LogPart, PageCursor, PatternTest,
    RunNowOutcome, SkippedTrigger, SkippedTriggerPage,
};
use tokio::sync::broadcast;

/// 要移出队列的排队执行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DequeueTarget {
    All,
    Runs(Vec<String>),
}

/// 自动任务宿主能力端口。
///
/// 规则（正在执行不能删除、停用时移出排队、单次任务过期不能启用等）都在实现方校验，
/// 前端的禁用和提示只是操作引导。按任务的操作都带 `server_id`：任务 ID 只在一台服务器里
/// 唯一，复制实例目录后两台服务器会有同 ID 的任务。记录存在各服务器自己的数据库里，
/// 任务删除后也只能靠它找到记录。
#[async_trait]
pub trait AutomationService: Send + Sync {
    /// 某服务器的任务，按创建时间排。读不出来的任务文件不在里面，见 [`Self::file_problems`]。
    async fn list(&self, server_id: &str) -> Result<Vec<AutomationTask>, AutomationServiceError>;

    /// 某服务器读不出来、不会运行的任务文件（和写坏了的设置文件）。
    async fn file_problems(
        &self,
        server_id: &str,
    ) -> Result<Vec<AutomationFileProblem>, AutomationServiceError>;

    async fn get(
        &self,
        server_id: &str,
        task_id: &str,
    ) -> Result<Option<AutomationTask>, AutomationServiceError>;

    async fn create(
        &self,
        draft: AutomationTaskDraft,
    ) -> Result<AutomationTask, AutomationServiceError>;

    /// 修改任务。正在执行的那次按修改前的设置执行完，排队的和之后的按新设置；
    /// 改为停用时排队的移出。
    /// `revision` 是打开编辑时任务的版本号（[`AutomationTask::revision`]）：文件在那之后
    /// 被软件外面改过时拒绝保存（`FileChanged`）。为空时不检查。
    async fn update(
        &self,
        server_id: &str,
        task_id: &str,
        draft: AutomationTaskDraft,
        revision: Option<&str>,
    ) -> Result<AutomationTask, AutomationServiceError>;

    /// 删除任务，记录保留。正在执行（包括还有排队）时拒绝。
    /// `revision` 是确认删除时看到的任务版本号：之后文件被软件外面改过（内存里已经读到，或者
    /// 磁盘上还没读到）时拒绝删除（`FileChanged`）。为空时只查磁盘上有没有没读到的修改。
    async fn delete(
        &self,
        server_id: &str,
        task_id: &str,
        revision: Option<&str>,
    ) -> Result<(), AutomationServiceError>;

    /// 启用或停用。停用时正在执行的那次执行完，排队的移出；重新启用时执行次数重新计。
    async fn set_enabled(
        &self,
        server_id: &str,
        task_id: &str,
        enabled: bool,
    ) -> Result<AutomationTask, AutomationServiceError>;

    /// 立即执行；正在执行时加入队列。
    async fn run_now(
        &self,
        server_id: &str,
        task_id: &str,
    ) -> Result<RunNowOutcome, AutomationServiceError>;

    /// 取消正在执行的 `run_id` 这一次，队列里的下一次接着开始。正在执行的已经不是这一次
    /// （已经结束、下一次已经开始）时什么都不做，免得连点或页面没刷新时取消了下一次。
    async fn cancel(
        &self,
        server_id: &str,
        task_id: &str,
        run_id: &str,
    ) -> Result<(), AutomationServiceError>;

    /// 正在执行的一次和排队中的几次，按执行顺序。
    async fn active_runs(
        &self,
        server_id: &str,
        task_id: &str,
    ) -> Result<Vec<AutomationRun>, AutomationServiceError>;

    /// 把排队中的执行移出队列，它们没开始过，不留记录。
    async fn dequeue(
        &self,
        server_id: &str,
        task_id: &str,
        target: DequeueTarget,
    ) -> Result<(), AutomationServiceError>;

    /// 看过“未执行”列表后，把卡片上的未执行次数清零。
    async fn mark_skipped_seen(
        &self,
        server_id: &str,
        task_id: &str,
    ) -> Result<(), AutomationServiceError>;

    /// 某服务器在时间区间内开始的执行（包括已删除任务的和排队中的）。
    async fn runs(
        &self,
        server_id: &str,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Vec<AutomationRun>, AutomationServiceError>;

    /// 某个任务的执行记录，从新到旧分页；`before` 是上一页最后一条（开始时间和编号）。
    async fn task_runs(
        &self,
        server_id: &str,
        task_id: &str,
        before: Option<PageCursor>,
        limit: u32,
    ) -> Result<AutomationRunPage, AutomationServiceError>;

    /// 按编号取一次执行（包括已删除任务的）。
    async fn get_run(
        &self,
        server_id: &str,
        run_id: &str,
    ) -> Result<Option<AutomationRun>, AutomationServiceError>;

    /// 某个任务没执行的触发，从新到旧分页；`before` 是上一页最后一条（时间和编号）。
    async fn skipped_triggers(
        &self,
        server_id: &str,
        task_id: &str,
        before: Option<PageCursor>,
        limit: u32,
    ) -> Result<SkippedTriggerPage, AutomationServiceError>;

    /// 某服务器在时间区间内没执行的触发（包括已删除任务的），日程用。
    async fn skipped_between(
        &self,
        server_id: &str,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Vec<SkippedTrigger>, AutomationServiceError>;

    /// 某服务器在时间区间内计划执行的时间点（日程用）：启用中的定时任务，从区间开始和
    /// 现在中较晚的那个算起；设了总执行次数的只算到剩余次数，每个任务最多
    /// [`PLANNED_PER_TASK`](crate::service::PLANNED_PER_TASK) 个。
    async fn planned_between(
        &self,
        server_id: &str,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Vec<AutomationPlannedRun>, AutomationServiceError>;

    /// 这台服务器的日志格式认得怎么样（编辑页提示和规则测试用）。
    async fn log_format(
        &self,
        server_id: &str,
    ) -> Result<AutomationLogFormat, AutomationServiceError>;

    /// 改这台服务器手动填写的日志前缀；`None` 或空白改回自动识别。正则写错时报
    /// [`AutomationServiceError::InvalidInput`]。返回改完后的日志格式。
    async fn set_log_prefix(
        &self,
        server_id: &str,
        prefix: Option<String>,
    ) -> Result<AutomationLogFormat, AutomationServiceError>;

    /// 试一个还没保存的日志前缀：每行拆成前缀和正文，前缀对不上的行只有正文。
    fn test_log_prefix(&self, prefix: &str, lines: Vec<String>) -> PatternTest;

    /// 用执行时相同的引擎和这台服务器的前缀，测试自定义规则里的一个正则（`part` 是它匹配哪一段）。
    async fn test_pattern(
        &self,
        server_id: &str,
        part: LogPart,
        pattern: &str,
        lines: Vec<String>,
    ) -> Result<PatternTest, AutomationServiceError>;

    /// 编辑页查询任务内容：所有问题（保存时用同一份规则把关）、下次执行时间预览等。
    fn inspect_draft(&self, draft: &AutomationTaskDraft) -> DraftInspection;

    /// 条件树写成表达式并排好格式（条件编辑弹窗切到“表达式”时用）。
    fn format_condition(&self, condition: &ConditionGroup) -> String;

    /// 表达式解析成条件树；写错时给出第几行第几列、什么问题。
    fn parse_condition(&self, text: &str) -> ConditionTextParse;

    /// 订阅要告诉用户的事：执行失败、未执行、“桌面通知”动作。怎么显示由宿主决定。
    /// 现在只有桌面端订阅；网页模式没有推送通道，收不到提醒（等上游 #1052 的推送）。
    fn subscribe_notices(&self) -> broadcast::Receiver<AutomationNotice>;

    /// 宿主已经订阅提醒、可以显示了。在这之前发出的提醒先存着（每条最多 5 秒），
    /// 调用时广播出去，之后直接广播；只有已经订阅的才收得到，所以要先订阅再调用。
    /// 调度器在宿主订阅之前就开始运行，不这样做启动时的提醒会丢。
    fn notices_ready(&self);

    /// 订阅任务状态变化。
    fn subscribe_changes(&self) -> broadcast::Receiver<AutomationChanged>;
}
