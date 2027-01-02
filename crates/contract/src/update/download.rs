//! 下载更新的结果模型。

use serde::{Deserialize, Serialize};

/// 下载更新的结果：已下载或已取消。下载失败不在这里，以错误返回。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum UpdateDownloadOutcome {
    /// 已下载（含校验），`file_path` 是更新文件的路径。
    Downloaded { file_path: String },
    /// 用户取消了下载（如在下载任务面板里取消）。
    Cancelled,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_with_outcome_tag() {
        let downloaded = UpdateDownloadOutcome::Downloaded { file_path: "/tmp/app.msi".into() };
        assert_eq!(
            serde_json::to_value(&downloaded).expect("serialize"),
            serde_json::json!({ "outcome": "downloaded", "file_path": "/tmp/app.msi" })
        );
        assert_eq!(
            serde_json::to_value(UpdateDownloadOutcome::Cancelled).expect("serialize"),
            serde_json::json!({ "outcome": "cancelled" })
        );
    }
}
