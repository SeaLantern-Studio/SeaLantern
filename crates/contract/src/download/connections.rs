//! 下载连接数上限设置。

use serde::{Deserialize, Serialize};

/// 总连接数（全部下载任务合计）的取值上限。
pub const MAX_TOTAL_CONNECTIONS: usize = 256;
/// 单任务连接数的取值上限。
pub const MAX_TASK_CONNECTIONS: usize = 64;
/// 单服务器连接数的取值上限。
pub const MAX_SERVER_CONNECTIONS: usize = 64;

/// 下载连接数的三个全局上限。
///
/// 用户填的值只要不超过上限就应该能跑到，所以要求
/// 单任务连接数 ≤ 单服务器连接数 ≤ 总连接数。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct DownloadConnectionLimits {
    /// 全部下载任务合计最多同时开几条连接。
    pub total: usize,
    /// 单个任务最多同时开几条连接（创建任务时没有指定连接数时使用）。
    pub per_task: usize,
    /// 同一个服务器（下载地址的主机名和端口）最多同时开几条连接。
    pub per_server: usize,
}

impl Default for DownloadConnectionLimits {
    fn default() -> Self {
        Self { total: 128, per_task: 8, per_server: 16 }
    }
}

/// 连接数设置不满足约束的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionLimitsError {
    /// 某一项不在允许的取值范围内。
    OutOfRange,
    /// 单任务连接数大于单服务器连接数。
    TaskExceedsServer,
    /// 单服务器连接数大于总连接数。
    ServerExceedsTotal,
}

impl ConnectionLimitsError {
    /// 不包含用户数据的稳定说明。
    pub fn message(self) -> &'static str {
        match self {
            Self::OutOfRange => "each connection limit must be within its allowed range",
            Self::TaskExceedsServer => {
                "per-task connections must not exceed per-server connections"
            }
            Self::ServerExceedsTotal => "per-server connections must not exceed total connections",
        }
    }
}

impl DownloadConnectionLimits {
    /// 检查取值范围和大小关系。
    pub fn validate(&self) -> Result<(), ConnectionLimitsError> {
        if !(1..=MAX_TOTAL_CONNECTIONS).contains(&self.total)
            || !(1..=MAX_TASK_CONNECTIONS).contains(&self.per_task)
            || !(1..=MAX_SERVER_CONNECTIONS).contains(&self.per_server)
        {
            return Err(ConnectionLimitsError::OutOfRange);
        }
        if self.per_task > self.per_server {
            return Err(ConnectionLimitsError::TaskExceedsServer);
        }
        if self.per_server > self.total {
            return Err(ConnectionLimitsError::ServerExceedsTotal);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid() {
        assert_eq!(DownloadConnectionLimits::default().validate(), Ok(()));
    }

    #[test]
    fn limits_must_be_ordered_and_in_range() {
        let limits =
            |total, per_task, per_server| DownloadConnectionLimits { total, per_task, per_server };
        assert_eq!(limits(0, 1, 1).validate(), Err(ConnectionLimitsError::OutOfRange));
        assert_eq!(limits(257, 8, 16).validate(), Err(ConnectionLimitsError::OutOfRange));
        assert_eq!(limits(128, 65, 64).validate(), Err(ConnectionLimitsError::OutOfRange));
        assert_eq!(limits(128, 32, 16).validate(), Err(ConnectionLimitsError::TaskExceedsServer));
        assert_eq!(limits(8, 8, 16).validate(), Err(ConnectionLimitsError::ServerExceedsTotal));
        assert_eq!(limits(16, 16, 16).validate(), Ok(()));
    }

    #[test]
    fn missing_fields_fall_back_to_defaults() {
        let limits: DownloadConnectionLimits = serde_json::from_str(r#"{"total":64}"#).unwrap();
        assert_eq!(limits, DownloadConnectionLimits { total: 64, per_task: 8, per_server: 16 });
    }
}
