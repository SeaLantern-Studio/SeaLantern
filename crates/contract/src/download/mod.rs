//! 下载任务的契约模型。
//!
//! 创建任务的请求、任务信息和状态、目标路径冲突的处理方式，以及下载连接数
//! 设置；应用层和 tauri / server 等宿主共用。

mod connections;
mod models;

pub use connections::{
    ConnectionLimitsError, DownloadConnectionLimits, MAX_SERVER_CONNECTIONS, MAX_TASK_CONNECTIONS,
    MAX_TOTAL_CONNECTIONS,
};
pub use models::{
    DownloadConflict, DownloadConflictPolicy, DownloadFailureCode, DownloadRequest,
    DownloadSegment, DownloadTaskInfo, DownloadTaskStatus,
};
