//! 服务器自动任务：定时计算、事件识别、变量和表达式、内容检查和记录存储。
//!
//! 任务定义存在实例的 `sl.json`（[`crate::config::instance::AutomationTaskEntry`]），
//! 执行记录、未执行记录和计数存在实例数据库里（[`store`]）。调度和执行在应用层。

pub mod condition_text;
pub mod event;
pub mod expr;
pub mod missed;
pub mod schedule;
pub mod store;
pub mod validate;

pub use event::{CompiledMatcher, DetectedEvent, EventVariables, LogFormat, ParsedLine};
pub use missed::MissedTimes;
pub use schedule::{INTERVAL_MAX_MINUTES, InvalidSchedule, Schedule};
pub use store::TaskCounters;
pub use validate::{DraftProblem, check_actions, normalize_draft};
