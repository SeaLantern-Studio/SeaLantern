//! 文件下载模块。
//!
//! 提供动态分段的多连接下载（通过 `DownloadManager`；文件大小未知时单连接
//! 整份下载）和一次性获取远程内容的工具。
//! 调用方通过 `DownloadManager::instance()` 获取全局下载管理器实例，
//! 使用 `create()` 或 `create_with_handle()` 启动下载任务。

pub(crate) mod chunk;
pub mod failure;
pub mod manager;
pub(crate) mod multi;
pub(crate) mod ownership;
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
pub use ownership::cleanup_stale_parts;
pub use single::{fetch_to_bytes, fetch_to_string};
pub use status::{DownloadError, DownloadSegment, DownloadSnapshot, DownloadStatus};
