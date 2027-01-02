//! 服务器自动任务：定时计算、事件识别、变量和表达式、内容检查和记录存储。
//!
//! 任务定义一个任务一个 YAML 文件，在实例目录的 `.sealantern/automation/tasks/` 下
//! （格式见 [`task_file`]，读写见 [`task_store`]）；执行记录、未执行记录和计数存在实例数据库里
//! （[`store`]）。调度和执行在应用层。

pub mod condition_text;
pub mod event;
pub mod expr;
pub mod missed;
pub mod regex_error;
pub mod schedule;
pub mod store;
pub mod task_file;
pub mod task_store;
pub mod validate;

pub use event::{
    CompiledMatcher, DetectedEvent, EventVariables, LogFamily, LogFormat, ParsedLine,
    family_for_core, family_for_ecosystems,
};
pub use missed::MissedTimes;
pub use schedule::{INTERVAL_MAX_MINUTES, InvalidSchedule, Schedule, local_time_zone};
pub use store::TaskCounters;
pub use task_file::{
    AutomationFileSettings, AutomationTaskEntry, DetectedFormat, FileProblem, TaskDocument,
};
pub use validate::{
    DraftProblem, ONCE_PASSED, TASK_TOO_LARGE, check_draft, draft_variables, loops_without_wait,
    normalize_draft,
};
