//! 应用更新检查与安装契约模型。

mod download;
mod models;
mod pending;

pub use download::UpdateDownloadOutcome;
pub use models::{UpdateInfo, UpdateSource};
pub use pending::PendingUpdate;
