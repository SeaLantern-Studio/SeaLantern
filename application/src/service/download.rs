//! 下载任务管理服务实现。
//!
//! 实现 [`crate::port::DownloadService`] 能力端口，包着基础层的全局下载
//! 管理器（[`DownloadManager::instance`]），管理下载任务的创建、查询、取消
//! 与清除。整个软件只有这一个下载管理器、一张任务表，其他功能（如 MC 资源
//! 市场的下载）创建的任务也在里面。
//!
//! 错误分层：内部以应用层主错误 [`DownloadError`] 为源头，暴露
//! [`DownloadService`] 时统一转为公共契约错误 [`DownloadServiceError`]。

use async_trait::async_trait;
use sealantern_contract::DownloadServiceError;
use sealantern_contract::download::{
    DownloadFailureCode, DownloadRequest, DownloadSegment, DownloadTaskInfo, DownloadTaskStatus,
};
use sealantern_infra::download::{
    DownloadFailureKind, DownloadManager, DownloadSnapshot, DownloadSpec,
};
use sealantern_infra::net::ClientProvider;

use crate::error::DownloadError;
use crate::port::DownloadService;

/// 服务使用的下载管理器。
enum Manager {
    /// 全局下载管理器（软件里使用）。
    Global,
    /// 自己持有的管理器（测试注入）。
    Owned(DownloadManager),
}

/// 基于 `infra` 下载能力的下载任务管理服务实现。
pub struct CoreDownloadService {
    manager: Manager,
}

impl CoreDownloadService {
    /// 包着全局下载管理器构造下载服务。
    pub fn new() -> Self {
        Self { manager: Manager::Global }
    }

    /// 用自己的下载管理器（从客户端获取器构造）构造下载服务，供测试注入。
    pub fn with_provider(client_provider: ClientProvider) -> Self {
        Self::with_manager(DownloadManager::with_provider(client_provider))
    }

    /// 用传入的下载管理器构造下载服务，供测试注入。
    pub fn with_manager(manager: DownloadManager) -> Self {
        Self { manager: Manager::Owned(manager) }
    }

    fn manager(&self) -> &DownloadManager {
        match &self.manager {
            Manager::Global => DownloadManager::instance(),
            Manager::Owned(manager) => manager,
        }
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
        if request.save_path.trim().is_empty() {
            return Err(DownloadError::InvalidInput.into());
        }
        // 其余参数（地址、连接数、发起方标识、sha256）由下载管理器检查。
        let task = self
            .manager()
            .create(DownloadSpec {
                url: request.url,
                save_path: request.save_path.into(),
                connections: request.thread_count,
                on_conflict: request.on_conflict,
                origin: request.origin,
                sha256: request.sha256,
            })
            .await
            .map_err(DownloadError::from)?;
        Ok(task.id.to_string())
    }

    async fn poll(&self, id: &str) -> Result<Option<DownloadTaskInfo>, DownloadServiceError> {
        let task_id = parse_task_id(id)?;
        let snapshot = self.manager().get_progress(task_id).await;
        Ok(snapshot.map(|snapshot| to_task_info(id, &snapshot)))
    }

    async fn list(
        &self,
        origin: Option<&str>,
    ) -> Result<Vec<DownloadTaskInfo>, DownloadServiceError> {
        let tasks = self
            .manager()
            .list(origin)
            .await
            .map_err(DownloadError::from)?;
        Ok(tasks
            .iter()
            .map(|(id, snapshot)| to_task_info(&id.to_string(), snapshot))
            .collect())
    }

    async fn clear(&self, id: &str) -> Result<(), DownloadServiceError> {
        let task_id = parse_task_id(id)?;
        self.manager()
            .clear(task_id)
            .await
            .map_err(DownloadError::from)?;
        Ok(())
    }

    async fn cancel(&self, id: &str) -> Result<DownloadTaskInfo, DownloadServiceError> {
        let task_id = parse_task_id(id)?;
        let snapshot = self
            .manager()
            .cancel(task_id)
            .await
            .ok_or(DownloadError::TaskNotFound)?;
        Ok(to_task_info(id, &snapshot))
    }
}

/// 把下载管理器的快照转成对外的任务信息。
fn to_task_info(id: &str, snapshot: &DownloadSnapshot) -> DownloadTaskInfo {
    DownloadTaskInfo {
        id: id.to_string(),
        total_size: snapshot.total_size,
        downloaded: snapshot.downloaded,
        progress: snapshot.progress_percentage,
        status: to_frontend_status(snapshot),
        is_finished: snapshot.is_finished,
        save_path: snapshot.save_path.to_string_lossy().into_owned(),
        origin: snapshot.origin.clone(),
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

/// 解析任务 ID 字符串为 UUID。
fn parse_task_id(id: &str) -> Result<uuid::Uuid, DownloadError> {
    uuid::Uuid::parse_str(id).map_err(|_| DownloadError::InvalidInput)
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
        DownloadFailureKind::ChecksumMismatch => DownloadFailureCode::ChecksumMismatch,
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
    } else if snapshot.started {
        DownloadTaskStatus::Downloading
    } else {
        DownloadTaskStatus::Pending
    }
}

#[cfg(test)]
mod tests {
    use sealantern_contract::download::DownloadConflictPolicy;

    use crate::port::DownloadService;

    use super::*;

    fn request(
        dir: &tempfile::TempDir,
        url: String,
        thread_count: Option<usize>,
    ) -> DownloadRequest {
        DownloadRequest {
            url,
            save_path: dir.path().join("file.zip").to_string_lossy().into_owned(),
            thread_count,
            on_conflict: DownloadConflictPolicy::Ask,
            origin: "download_view.file".to_owned(),
            sha256: None,
        }
    }

    async fn wait_finished(service: &CoreDownloadService, id: &str) -> DownloadTaskInfo {
        loop {
            let info = service.poll(id).await.unwrap().expect("task exists");
            if info.is_finished {
                return info;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn provider_failure_becomes_a_failed_task_without_network() {
        // 假 provider：任务开始时被调用并返回失败，不会发出网络请求；创建本身
        // 只检查参数和路径冲突，其余失败都表现为任务失败。
        let dir = tempfile::tempdir().unwrap();
        let service = CoreDownloadService::with_provider(Box::new(|| {
            Err(sealantern_infra::net::NetError::Config("模拟获取客户端失败".into()))
        }));
        let id = service
            .create(request(&dir, "https://example.com/file.zip".to_owned(), None))
            .await
            .expect("task is created");
        let info = wait_finished(&service, &id).await;
        assert!(matches!(info.status, DownloadTaskStatus::Error(_)), "{:?}", info.status);
        assert_eq!(info.origin, "download_view.file");
        assert!(info.save_path.ends_with("file.zip"), "{}", info.save_path);
    }

    #[tokio::test]
    async fn cancel_reports_the_final_state() {
        let dir = tempfile::tempdir().unwrap();
        let service = CoreDownloadService::with_provider(Box::new(|| {
            Err(sealantern_infra::net::NetError::Config("模拟获取客户端失败".into()))
        }));
        let missing = uuid::Uuid::new_v4().to_string();
        assert_eq!(service.cancel(&missing).await, Err(DownloadServiceError::TaskNotFound));

        let id = service
            .create(request(&dir, "https://example.com/file.zip".to_owned(), None))
            .await
            .expect("task is created");
        // 任务开始时获取客户端就失败；之后再取消已经来不及，原样返回失败。
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let info = service.cancel(&id).await.expect("task exists");
        assert!(info.is_finished);
        assert!(matches!(info.status, DownloadTaskStatus::Error(_)), "{:?}", info.status);
        assert_ne!(info.error_code, Some(DownloadFailureCode::Cancelled));
        // 结束的任务留在列表里，再取消还是原样返回。
        assert_eq!(service.cancel(&id).await, Ok(info));
    }

    #[tokio::test]
    async fn list_and_clear() {
        let dir = tempfile::tempdir().unwrap();
        let service = CoreDownloadService::with_provider(Box::new(|| {
            Err(sealantern_infra::net::NetError::Config("模拟获取客户端失败".into()))
        }));
        let first = service
            .create(request(&dir, "https://example.com/a.zip".to_owned(), None))
            .await
            .unwrap();
        let mut other = request(&dir, "https://example.com/b.zip".to_owned(), None);
        other.save_path = dir.path().join("b.zip").to_string_lossy().into_owned();
        other.origin = "create_server_view".to_owned();
        let second = service.create(other).await.unwrap();
        wait_finished(&service, &first).await;
        wait_finished(&service, &second).await;

        let ids =
            |tasks: Vec<DownloadTaskInfo>| tasks.into_iter().map(|t| t.id).collect::<Vec<_>>();
        assert_eq!(ids(service.list(None).await.unwrap()), vec![second.clone(), first.clone()]);
        assert_eq!(
            ids(service.list(Some("create_server_view")).await.unwrap()),
            vec![second.clone()]
        );
        assert_eq!(service.list(Some("Bad Origin")).await, Err(DownloadServiceError::InvalidInput));

        assert_eq!(service.clear(&second).await, Ok(()));
        assert_eq!(service.clear(&second).await, Err(DownloadServiceError::TaskNotFound));
        assert_eq!(service.poll(&second).await, Ok(None));
        assert_eq!(ids(service.list(None).await.unwrap()), vec![first]);
        assert_eq!(service.clear("not-a-uuid").await, Err(DownloadServiceError::InvalidInput));
    }

    #[tokio::test]
    async fn clearing_an_unfinished_task_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        // 只监听、不应答的本地端口：连接建得上，请求一直等不到响应，任务停在进行中。
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/file.zip", listener.local_addr().unwrap());
        let client = sealantern_infra::net::NetClient::from_config(
            &sealantern_infra::net::ClientConfig::default(),
        )
        .unwrap();
        let service = CoreDownloadService::with_provider(Box::new(move || Ok(client.clone())));
        let id = service.create(request(&dir, url, None)).await.unwrap();
        assert_eq!(service.clear(&id).await, Err(DownloadServiceError::TaskNotFinished));
        assert!(!service.poll(&id).await.unwrap().unwrap().is_finished, "任务不动");
        service.cancel(&id).await.unwrap();
        assert_eq!(service.clear(&id).await, Ok(()));
        drop(listener);
    }

    #[tokio::test]
    async fn zero_thread_count_is_invalid() {
        let dir = tempfile::tempdir().unwrap();
        let service =
            CoreDownloadService::with_provider(Box::new(|| panic!("无效输入不应获取客户端")));
        let error = service
            .create(request(&dir, "https://example.com/file.zip".to_owned(), Some(0)))
            .await
            .expect_err("zero threads must fail");
        assert_eq!(error, DownloadServiceError::InvalidInput);
    }

    #[tokio::test]
    async fn existing_file_is_reported_as_a_conflict() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("file.zip"), b"old").unwrap();
        let service = CoreDownloadService::with_provider(Box::new(|| panic!("冲突时不应开始下载")));
        let error = service
            .create(request(&dir, "https://example.com/file.zip".to_owned(), None))
            .await
            .expect_err("asking must report the conflict");
        assert_eq!(error, DownloadServiceError::FileExists);
        assert_eq!(serde_json::to_string(&error).unwrap(), "\"file_exists\"");
    }

    /// 对每个请求都返回 404 的本地 HTTP 服务器，返回其地址。
    fn spawn_not_found_server() -> std::net::SocketAddr {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        });
        addr
    }

    #[tokio::test]
    #[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-application download -- --ignored"]
    async fn failed_task_reports_failure_code_and_http_status() {
        let addr = spawn_not_found_server();
        let dir = tempfile::tempdir().unwrap();
        let service = CoreDownloadService::with_provider(Box::new(|| {
            sealantern_infra::net::NetClient::from_settings()
        }));
        let id = service
            .create(request(&dir, format!("http://{addr}/missing.jar"), None))
            .await
            .expect("task is created");
        let info = wait_finished(&service, &id).await;

        assert!(matches!(info.status, DownloadTaskStatus::Error(_)), "{:?}", info.status);
        assert_eq!(info.error_code, Some(DownloadFailureCode::NotFound));
        assert_eq!(info.http_status, Some(404));
        let json = serde_json::to_string(&info).unwrap();
        assert!(json.contains(r#""error_code":"not_found""#), "{json}");
        assert!(json.contains(r#""http_status":404"#), "{json}");
        assert!(json.contains(r#""segments":[]"#), "没有开始分段下载时不应有区间: {json}");
        assert!(
            std::fs::read_dir(dir.path()).unwrap().next().is_none(),
            "第一条请求就失败时不应建任何文件"
        );
    }

    fn snapshot() -> DownloadSnapshot {
        DownloadSnapshot {
            save_path: std::path::PathBuf::from("file.zip"),
            origin: "test".to_owned(),
            started: true,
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
            Kind::FileChanged,
            Kind::Network,
            Kind::FileWrite,
            Kind::ChecksumMismatch,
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
