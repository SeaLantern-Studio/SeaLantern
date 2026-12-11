//! 多线程文件下载器实现。
//!
//! `Downloader` 不对外公开，多线程下载请通过 `DownloadManager` 使用。

use std::sync::Arc;

use crate::download::chunk::{SegmentConfig, StreamContext};
use crate::download::failure::DownloadFailure;
use crate::download::ownership::PathClaim;
use crate::download::status::{DownloadError, DownloadStatus};
use crate::download::tasks::{SegmentedJob, spawn_segmented_download, spawn_stream_download};
use crate::net::client::{NetClient, RemoteFileInfo};
use crate::net::{ClientProvider, NetError};
use crate::observability;

/// 探测请求遇到限流（429）时最多重试几次。
///
/// 5xx 与连接错误已由 `RequestBuilder` 重试；429 不在其中，这里单独处理。
const PROBE_THROTTLE_RETRIES: u32 = 3;

/// 多线程下载器。
///
/// 持有一个客户端获取器（provider），在每次下载开始时获取当前
/// 全局客户端，避免缓存固定客户端导致代理更新不生效。
pub(crate) struct Downloader {
    client_provider: ClientProvider,
    config: SegmentConfig,
}

impl Downloader {
    /// 创建一个下载器。
    ///
    /// # Parameters
    ///
    /// - `client_provider`: 每次下载开始时调用的客户端获取器
    pub(crate) fn new(client_provider: ClientProvider) -> Self {
        Self {
            client_provider,
            config: SegmentConfig::default(),
        }
    }

    /// 使用自定义调度参数创建下载器（场景测试用较短的超时与退避）。
    #[cfg(test)]
    pub(crate) fn with_config(client_provider: ClientProvider, config: SegmentConfig) -> Self {
        Self { client_provider, config }
    }

    /// 下载文件并返回一个可查询进度的状态句柄。
    ///
    /// 流程：
    /// 1. 获取当前全局客户端并探测远端文件信息（是否支持 Range、文件大小）
    /// 2. 创建并预分配本地文件
    /// 3. 启动后台调度：从一条连接开始，按需逐步切分出更多连接
    ///    （不支持 Range 时始终只用一条连接）
    ///
    /// 服务器没有给出文件大小时跳过 2，在后台用一条连接整份下载。
    ///
    /// 启动阶段的失败（探测被拒、创建文件失败等）不作为 `Err` 返回，而是
    /// 返回一个已失败的状态，与下载中途的失败一样携带结构化原因，宿主只需
    /// 处理一条路径。只有参数无效或无法获取客户端时才返回 `Err`。
    ///
    /// # Parameters
    ///
    /// - `url`: 下载地址
    /// - `output_path`: 本地保存路径
    /// - `thread_count`: 同时使用的连接数上限
    ///
    /// # Returns
    ///
    /// 返回 `Arc<DownloadStatus>`，可通过 `snapshot()` 查询实时进度。
    pub async fn download(
        &self,
        url: &str,
        output_path: &str,
        thread_count: usize,
    ) -> Result<Arc<DownloadStatus>, DownloadError> {
        if thread_count == 0 {
            return Err(DownloadError::Message("Thread count must be positive".to_string()));
        }

        let client = (self.client_provider)()?;
        match self.start(client, url, output_path, thread_count).await {
            Ok(status) => Ok(status),
            Err(err) => {
                observability::download_failed(url, &err);
                let status = Arc::new(DownloadStatus::new(0));
                status.fail(err.failure(), err.to_string()).await;
                Ok(status)
            }
        }
    }

    async fn start(
        &self,
        client: NetClient,
        url: &str,
        output_path: &str,
        thread_count: usize,
    ) -> Result<Arc<DownloadStatus>, DownloadError> {
        // 建文件前登记路径，之前用这个路径的任务收尾时就不会动新任务的文件。
        // 下载期间只写临时文件，完成后才改名成目标文件。
        let claim = PathClaim::take(output_path);
        let part_path = claim.part_path();
        let remote = match prepare(&client, url, &part_path, &self.config).await {
            Ok(remote) => remote,
            Err(err) => {
                claim.discard();
                return Err(err);
            }
        };

        // 服务器未提供 Content-Length（如 chunked 响应）：无法预分配和分段，
        // 改为单连接整份下载，同样在后台进行，失败后从头重试。
        if remote.total_size == 0 {
            let status = Arc::new(DownloadStatus::new(0));
            observability::download_started(url, 0, 1);
            spawn_stream_download(
                StreamContext {
                    client,
                    url: url.to_string(),
                    path: part_path,
                    status: Arc::clone(&status),
                    config: self.config.clone(),
                },
                claim,
            );
            return Ok(status);
        }

        let actual_thread_count = if remote.supports_range {
            thread_count
        } else {
            1
        };

        let status = Arc::new(DownloadStatus::new(remote.total_size));

        observability::download_started(url, remote.total_size, actual_thread_count);

        spawn_segmented_download(SegmentedJob {
            client,
            url: url.to_string(),
            path: part_path,
            status: Arc::clone(&status),
            config: self.config.clone(),
            remote,
            max_connections: actual_thread_count,
            claim,
        });

        Ok(status)
    }
}

/// 探测远端文件；大小已知时建好本地文件并预分配到完整大小。
///
/// 首次下载和服务器上的文件变化后从头重下都走这里。
pub(super) async fn prepare(
    client: &NetClient,
    url: &str,
    output_path: &str,
    config: &SegmentConfig,
) -> Result<RemoteFileInfo, DownloadError> {
    let remote = probe_with_retry(client, url, config).await?;
    if remote.total_size == 0 {
        return Ok(remote);
    }

    if let Some(parent) = std::path::Path::new(output_path).parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let file = tokio::fs::File::create(output_path).await?;
    if let Err(err) = file.set_len(remote.total_size).await {
        drop(file);
        let _ = tokio::fs::remove_file(output_path).await;
        return Err(err.into());
    }
    Ok(remote)
}

/// 探测远端文件；被限流时按退避重试几次。
async fn probe_with_retry(
    client: &NetClient,
    url: &str,
    config: &SegmentConfig,
) -> Result<RemoteFileInfo, DownloadError> {
    let mut attempt = 0;
    loop {
        match client.probe(url).await {
            Err(NetError::Response(429, _)) if attempt < PROBE_THROTTLE_RETRIES => {
                attempt += 1;
                let delay = config
                    .retry_base_delay
                    .saturating_mul(1 << attempt)
                    .min(config.retry_max_delay);
                observability::request_retry(url, attempt, &"rate limited by server (HTTP 429)");
                tokio::time::sleep(delay).await;
            }
            Err(NetError::Response(429, _)) => {
                return Err(DownloadError::Failed {
                    failure: DownloadFailure::from_http_status(429),
                    message: format!(
                        "rate limited by server (HTTP 429); still failing after {PROBE_THROTTLE_RETRIES} retries"
                    ),
                });
            }
            result => return Ok(result?),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::NetClient;

    fn test_client_provider() -> ClientProvider {
        Box::new(|| NetClient::from_config(&Default::default()))
    }

    #[tokio::test]
    async fn downloader_creation() {
        let downloader = Downloader::new(test_client_provider());
        let result = downloader
            .download("https://example.com/test", "/tmp/test", 0)
            .await;
        assert!(result.is_err());
    }
}
