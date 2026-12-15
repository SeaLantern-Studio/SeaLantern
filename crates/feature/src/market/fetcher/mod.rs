//! 资源获取器（Fetcher）模块。
//!
//! 提供 [`Fetcher`] trait 定义以及各平台的实现（Spigot、Modrinth）。
//! 还包含通用的 `download_file` 辅助函数，供各平台实现复用。

pub mod models;
mod modrinth;
mod spiget;
pub mod traits;

use sealantern_contract::download::DownloadConflictPolicy;
use sealantern_infra::download::{CreateError, CreatedTask, DownloadManager, DownloadSpec};

pub use models::VersionFile;
pub use traits::Fetcher;

use crate::market::MarketError;
pub use modrinth::ModrinthFetcher;
pub use spiget::SpigetFetcher;

/// 市场 API 请求使用的 User-Agent。
const USER_AGENT: &str = "SeaLantern/feature/0.1.0";

/// 通用的文件下载函数：在全局下载管理器里创建下载任务。
///
/// 连接数用设置里的单任务连接数。
///
/// # Parameters
/// - `url` — 文件的下载链接
/// - `destination` — 本地保存路径（包含文件名）
/// - `on_conflict` — 目标路径冲突时的处理方式，由调用方决定
/// - `origin` — 发起方标识，由调用方决定
///
/// # Returns
/// 返回任务编号和状态句柄，可用于跟踪进度、取消任务。
///
/// # Errors
/// 目标路径冲突时返回 [`MarketError::Conflict`]；参数无效时返回
/// [`MarketError::Download`]。其余失败（连不上、404 等）表现为任务失败。
pub(crate) async fn download_file(
    url: &str,
    destination: &str,
    on_conflict: DownloadConflictPolicy,
    origin: &str,
) -> Result<CreatedTask, MarketError> {
    DownloadManager::instance()
        .create(DownloadSpec {
            url: url.to_string(),
            save_path: destination.into(),
            connections: None,
            on_conflict,
            origin: origin.to_string(),
            sha256: None,
        })
        .await
        .map_err(|error| match error {
            CreateError::Conflict(conflict) => MarketError::Conflict(conflict),
            CreateError::InvalidInput(_) => MarketError::download(error.to_string()),
        })
}
