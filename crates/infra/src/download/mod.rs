//! 文件下载模块。
//!
//! 提供动态分段的多连接下载（通过 `DownloadManager`；文件大小未知时单连接
//! 整份下载）和一次性获取远程内容的工具。
//! 整个软件共用 `DownloadManager::instance()` 这一个下载管理器，用
//! `create()` 启动下载任务。

pub(crate) mod config;
pub(crate) mod connection;
pub mod error;
pub(crate) mod fetch;
pub(crate) mod limits;
pub mod manager;
pub(crate) mod parts;
pub(crate) mod paths;
pub(crate) mod response;
#[cfg(test)]
mod scenarios;
pub(crate) mod scheduler;
pub(crate) mod segments;
pub mod status;
pub(crate) mod task;
#[cfg(test)]
mod test_server;

pub use error::{DownloadError, DownloadFailure, DownloadFailureKind};
pub use fetch::{fetch_to_bytes, fetch_to_string};
pub use limits::{apply_connection_limits, connection_limits};
pub use manager::{
    ClearError, CreateError, CreatedTask, DownloadManager, DownloadSpec, InvalidOrigin,
};
pub use parts::cleanup_stale_parts;
pub use status::{DownloadSegment, DownloadSnapshot, DownloadStatus};
