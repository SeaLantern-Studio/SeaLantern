//! 下载任务管理服务实现。
//!
//! 实现 [`crate::port::DownloadService`] 能力端口，显式持有
//! `infra` 的 [`DownloadManager`]（而非被其全局单例反向绑定），管理
//! 下载任务的创建、进度查询与取消。
//!
//! 错误分层：内部以应用层主错误 [`DownloadError`] 为源头，暴露
//! [`DownloadService`] 时统一转为公共契约错误 [`DownloadServiceError`]。

use async_trait::async_trait;
use sealantern_contract::DownloadServiceError;
use sealantern_contract::download::{
    DownloadFailureCode, DownloadRequest, DownloadSegment, DownloadTaskInfo, DownloadTaskStatus,
};
use sealantern_infra::download::{DownloadFailureKind, DownloadManager, DownloadSnapshot};
use sealantern_infra::net::{ClientProvider, global_client_provider};

use crate::error::DownloadError;
use crate::port::DownloadService;

/// 下载线程数上限（防止资源滥用）。
const MAX_DOWNLOAD_THREAD_COUNT: usize = 64;

/// 调用方未指定线程数时使用的默认值。
///
/// 下载器会从一条连接开始按需增加，这里只是上限；取值偏保守，避免对限流
/// 严格的镜像站一次发起过多连接。
const DEFAULT_DOWNLOAD_THREAD_COUNT: usize = 8;

/// 基于 `infra` 下载能力的下载任务管理服务实现。
pub struct CoreDownloadService {
    /// 下载任务管理器（显式持有，非全局单例）。
    manager: DownloadManager,
}

impl CoreDownloadService {
    /// 以全局网络客户端构造下载服务。
    ///
    /// 下载管理器内部持有全局客户端 provider，每次创建下载任务时
    /// 获取当前全局客户端，与代理设置保持一致。
    pub fn new() -> Self {
        Self {
            manager: DownloadManager::with_provider(global_client_provider()),
        }
    }

    /// 从客户端获取器构造下载服务（便于测试注入假 provider）。
    pub fn with_provider(client_provider: ClientProvider) -> Self {
        Self {
            manager: DownloadManager::with_provider(client_provider),
        }
    }

    /// 从既有管理器构造下载服务（便于测试注入）。
    pub fn with_manager(manager: DownloadManager) -> Self {
        Self { manager }
    }
}

impl Default for CoreDownloadService {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl DownloadService for CoreDownloadService {
    async fn create(&self, request: DownloadRequest) -> Result<String, DownloadServiceError> {
        if request.url.trim().is_empty() || request.save_path.trim().is_empty() {
            return Err(DownloadError::InvalidInput.into());
        }
        // 校验线程数范围，避免 0 或超大值传播到 infra 层（资源滥用/意外错误）。
        let thread_count = request
            .thread_count
            .unwrap_or(DEFAULT_DOWNLOAD_THREAD_COUNT);
        if thread_count == 0 || thread_count > MAX_DOWNLOAD_THREAD_COUNT {
            return Err(DownloadError::InvalidInput.into());
        }

        let (id, _) = self
            .manager
            .create_with_handle(&request.url, &request.save_path, thread_count)
            .await
            .map_err(DownloadError::from)?;
        Ok(id.to_string())
    }

    async fn poll(&self, id: &str) -> Result<Option<DownloadTaskInfo>, DownloadServiceError> {
        let task_id = parse_task_id(id)?;
        Ok(self
            .manager
            .get_progress(task_id)
            .await
            .map(|snapshot| to_task_info(id, &snapshot)))
    }

    async fn cancel(&self, id: &str) -> Result<(), DownloadServiceError> {
        let task_id = parse_task_id(id)?;
        self.manager.cancel(task_id).await;
        Ok(())
    }
}

/// 解析任务 ID 字符串为 UUID。
fn parse_task_id(id: &str) -> Result<uuid::Uuid, DownloadError> {
    uuid::Uuid::parse_str(id).map_err(|_| DownloadError::InvalidInput)
}

/// 将 infra 的下载快照映射为契约里的任务信息。
fn to_task_info(id: &str, snapshot: &DownloadSnapshot) -> DownloadTaskInfo {
    DownloadTaskInfo {
        id: id.to_string(),
        total_size: snapshot.total_size,
        downloaded: snapshot.downloaded,
        progress: snapshot.progress_percentage,
        status: to_frontend_status(snapshot),
        is_finished: snapshot.is_finished,
        error_code: snapshot
            .failure
            .map(|failure| to_failure_code(failure.kind)),
        http_status: snapshot.failure.and_then(|failure| failure.http_status),
        segments: snapshot
            .segments
            .iter()
            .map(|seg| DownloadSegment {
                start: seg.start,
                end: seg.end,
                done: seg.done,
                active: seg.active,
            })
            .collect(),
    }
}

/// 将 infra 的失败类别映射为契约失败码。
fn to_failure_code(kind: DownloadFailureKind) -> DownloadFailureCode {
    match kind {
        DownloadFailureKind::RateLimited => DownloadFailureCode::RateLimited,
        DownloadFailureKind::NotFound => DownloadFailureCode::NotFound,
        DownloadFailureKind::AccessDenied => DownloadFailureCode::AccessDenied,
        DownloadFailureKind::ServerError => DownloadFailureCode::ServerError,
        DownloadFailureKind::RangeUnsupported => DownloadFailureCode::RangeUnsupported,
        DownloadFailureKind::FileChanged => DownloadFailureCode::FileChanged,
        DownloadFailureKind::Network => DownloadFailureCode::Network,
        DownloadFailureKind::FileWrite => DownloadFailureCode::FileWrite,
        DownloadFailureKind::Cancelled => DownloadFailureCode::Cancelled,
        DownloadFailureKind::Other => DownloadFailureCode::Other,
    }
}

/// 将后端下载快照映射为前端任务状态。
fn to_frontend_status(snapshot: &DownloadSnapshot) -> DownloadTaskStatus {
    if let Some(error) = &snapshot.error {
        DownloadTaskStatus::Error(error.clone())
    } else if snapshot.is_finished {
        DownloadTaskStatus::Completed
    } else if snapshot.downloaded > 0 {
        DownloadTaskStatus::Downloading
    } else {
        DownloadTaskStatus::Pending
    }
}

#[cfg(test)]
mod tests {
    use crate::port::DownloadService;

    use super::*;

    #[tokio::test]
    async fn provider_failure_propagates_without_network() {
        // 假 provider：每次创建任务前被调用并返回失败，验证不会发出网络请求。
        let service = CoreDownloadService::with_provider(Box::new(|| {
            Err(sealantern_infra::net::NetError::Config("模拟获取客户端失败".into()))
        }));
        let request = DownloadRequest {
            url: "https://example.com/file.zip".to_owned(),
            save_path: "C:\\temp\\file.zip".to_owned(),
            thread_count: Some(8),
        };

        let error = service
            .create(request)
            .await
            .expect_err("provider failure must fail");
        assert_eq!(error, DownloadServiceError::OperationFailed);
    }

    #[tokio::test]
    async fn omitted_thread_count_uses_backend_default() {
        // 未指定线程数应通过校验（走到获取客户端这一步才失败），而不是被当作无效输入。
        let service = CoreDownloadService::with_provider(Box::new(|| {
            Err(sealantern_infra::net::NetError::Config("模拟获取客户端失败".into()))
        }));
        let request = DownloadRequest {
            url: "https://example.com/file.zip".to_owned(),
            save_path: "C:\\temp\\file.zip".to_owned(),
            thread_count: None,
        };

        let error = service
            .create(request)
            .await
            .expect_err("provider failure must fail");
        assert_eq!(error, DownloadServiceError::OperationFailed);
    }

    #[tokio::test]
    async fn zero_thread_count_is_invalid() {
        let service =
            CoreDownloadService::with_provider(Box::new(|| panic!("无效输入不应获取客户端")));
        let request = DownloadRequest {
            url: "https://example.com/file.zip".to_owned(),
            save_path: "C:\\temp\\file.zip".to_owned(),
            thread_count: Some(0),
        };

        let error = service
            .create(request)
            .await
            .expect_err("zero threads must fail");
        assert_eq!(error, DownloadServiceError::InvalidInput);
    }

    fn snapshot() -> DownloadSnapshot {
        DownloadSnapshot {
            downloaded: 600,
            total_size: 1000,
            progress_percentage: 60.0,
            is_finished: false,
            error: None,
            failure: None,
            segments: vec![
                sealantern_infra::download::DownloadSegment {
                    start: 0,
                    end: 500,
                    done: true,
                    active: false,
                },
                sealantern_infra::download::DownloadSegment {
                    start: 500,
                    end: 600,
                    done: false,
                    active: true,
                },
            ],
        }
    }

    #[test]
    fn task_info_carries_progress_and_segments() {
        let info = to_task_info("t1", &snapshot());
        assert_eq!(info.id, "t1");
        assert_eq!((info.downloaded, info.total_size), (600, 1000));
        assert_eq!(info.status, DownloadTaskStatus::Downloading);
        assert_eq!((info.error_code, info.http_status), (None, None));
        assert_eq!(
            info.segments,
            vec![
                DownloadSegment {
                    start: 0,
                    end: 500,
                    done: true,
                    active: false
                },
                DownloadSegment {
                    start: 500,
                    end: 600,
                    done: false,
                    active: true
                },
            ]
        );
    }

    #[test]
    fn task_info_carries_failure_code_and_http_status() {
        let mut failed = snapshot();
        failed.is_finished = true;
        failed.error = Some("HTTP 429".into());
        failed.failure = Some(sealantern_infra::download::DownloadFailure {
            kind: DownloadFailureKind::RateLimited,
            http_status: Some(429),
        });
        let info = to_task_info("t1", &failed);
        assert_eq!(info.error_code, Some(DownloadFailureCode::RateLimited));
        assert_eq!(info.http_status, Some(429));
        assert!(matches!(info.status, DownloadTaskStatus::Error(_)));
    }

    #[test]
    fn every_failure_kind_has_its_own_code() {
        use DownloadFailureKind as Kind;
        let kinds = [
            Kind::RateLimited,
            Kind::NotFound,
            Kind::AccessDenied,
            Kind::ServerError,
            Kind::RangeUnsupported,
            Kind::Network,
            Kind::FileWrite,
            Kind::Cancelled,
            Kind::Other,
        ];
        let codes: std::collections::HashSet<_> = kinds
            .into_iter()
            .map(|kind| format!("{:?}", to_failure_code(kind)))
            .collect();
        assert_eq!(codes.len(), kinds.len());
    }
}
