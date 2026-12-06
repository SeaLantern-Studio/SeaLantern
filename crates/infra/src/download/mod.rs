//! 文件下载模块。
//!
//! 提供动态分段的多连接下载（通过 `DownloadManager`）和单线程流式下载。
//! 调用方通过 `DownloadManager::instance()` 获取全局下载管理器实例，
//! 使用 `create()` 或 `create_with_handle()` 启动下载任务。

pub(crate) mod chunk;
pub mod failure;
pub mod manager;
pub(crate) mod multi;
#[cfg(test)]
mod scenarios;
pub(crate) mod segments;
pub(crate) mod single;
pub mod status;
pub(crate) mod tasks;
#[cfg(test)]
mod test_server;

pub use failure::{DownloadFailure, DownloadFailureKind};
pub use manager::DownloadManager;
pub use single::{fetch_to_bytes, fetch_to_string, stream_download};
pub use status::{DownloadError, DownloadSegment, DownloadSnapshot, DownloadStatus};
