//! 下载任务的执行：发出第一条请求、按响应决定怎么下、校验并改名。
//!
//! 没有单独的探测请求：第一条请求就是普通的下载请求（不带范围），从它的
//! 响应头得到文件大小、是否支持分段和版本校验信息，响应体直接作为第一段
//! 继续读。之后的流程：
//!
//! - 大小已知：建好预分配的临时文件，交给调度器逐步加连接（见 `tasks.rs`）；
//!   能不能多连接、断线能不能续传，取决于服务器是否支持分段，以及有没有
//!   办法确认各次请求拿到的是同一份文件（强校验信息或任务带的 sha256）。
//! - 大小未知：一条连接整份下载，失败后从头重来。
//! - 大小为 0：直接得到空文件。
//!
//! 下载期间发现服务器上的文件变了、又没有连接能接着把它读完（见
//! `tasks.rs`），就换一个新的临时文件从头重下，最多 `MAX_RESTARTS` 次；重下
//! 时按第一次的规则重新判断能用几条连接（同 Chrome）。下完后先刷盘、校验
//! sha256（如有），再改名成目标文件。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::download::chunk::{
    Clients, DownloadContext, Failure, OpenResponse, SegmentConfig, StreamContext, is_outdated,
    send, stream_whole,
};
use crate::download::failure::{DownloadFailure, DownloadFailureKind};
use crate::download::limits::{ConnectionLimiter, ConnectionPermit};
use crate::download::parts::PartFile;
use crate::download::response::{RangeSupport, RemoteInfo, Validator, check_response};
use crate::download::status::{DownloadError, DownloadStatus};
use crate::download::tasks::{Scheduler, backoff};
use crate::net::ClientProvider;
use crate::net::client::NetClient;
use crate::observability;

/// 服务器上的文件中途变化时，最多从头重下几次。
const MAX_RESTARTS: u32 = 2;

/// 下载器：持有客户端获取器、调度参数和连接数限制器。
pub(crate) struct Downloader {
    /// 每次发请求前取当前的客户端（跟随代理设置的变化）。
    clients: Clients,
    pub(super) config: SegmentConfig,
    pub(super) limiter: Arc<ConnectionLimiter>,
}

/// 一个任务的下载输入。
pub(super) struct TaskJob {
    pub url: String,
    /// 下载地址的主机名和端口，用于单服务器连接数。
    pub server: Arc<str>,
    pub target: PathBuf,
    pub status: Arc<DownloadStatus>,
    /// 任务自己的连接数上限；为 `None` 时用设置里的单任务连接数。
    pub connections: Option<usize>,
    pub sha256: Option<[u8; 32]>,
}

impl TaskJob {
    /// 当前的单任务连接数上限。
    pub fn max_connections(&self, limiter: &ConnectionLimiter) -> usize {
        self.connections
            .unwrap_or_else(|| limiter.limits().per_task)
            .max(1)
    }
}

fn cancelled() -> DownloadError {
    DownloadError::Cancelled("download cancelled".to_string())
}

impl Downloader {
    pub(crate) fn new(
        client_provider: ClientProvider,
        config: SegmentConfig,
        limiter: Arc<ConnectionLimiter>,
    ) -> Self {
        Self {
            clients: Arc::from(client_provider),
            config,
            limiter,
        }
    }

    /// 下载、校验并改名成目标文件。
    pub(super) async fn run(&self, job: &TaskJob) -> Result<(), DownloadError> {
        let part = self.download(job).await?;
        settle(part, job.sha256, &job.status).await
    }

    /// 取当前的客户端，发请求前调用。
    fn client(&self) -> Result<NetClient, DownloadError> {
        Ok((self.clients)()?)
    }

    /// 下载到临时文件，返回下完的临时文件。
    async fn download(&self, job: &TaskJob) -> Result<PartFile, DownloadError> {
        let cancel = job.status.cancel_token.clone();
        let mut restarts = 0;
        loop {
            let (first, permit) = self.first_request(job, &cancel).await?;
            let info = RemoteInfo::from_response(&first.response);
            job.status.mark_started(info.total_size);
            let part = PartFile::create(&job.target, info.total_size)
                .await
                .map_err(|err| DownloadError::Failed {
                    failure: DownloadFailure::new(DownloadFailureKind::FileWrite),
                    message: format!("failed to create the temporary file: {err}"),
                })?;
            let result = match info.total_size {
                Some(0) => Ok(()),
                None => {
                    observability::download_started(&job.url, 0, 1);
                    self.stream(job, part.path().to_path_buf(), first, permit, &cancel)
                        .await
                }
                Some(total) => self.segmented(job, &part, total, info, first, permit).await,
            };
            let changed = matches!(
                &result,
                Err(err) if err.failure().kind == DownloadFailureKind::FileChanged
            );
            match result {
                Ok(()) => return Ok(part),
                Err(_) if changed && restarts < MAX_RESTARTS && !cancel.is_cancelled() => {
                    part.discard();
                    restarts += 1;
                    job.status.restart();
                    tracing::warn!(
                        target: observability::DOWNLOAD_TARGET,
                        url = %job.url,
                        restarts,
                        "file on server changed, downloading again from the start"
                    );
                }
                Err(err) => {
                    part.discard();
                    return Err(err);
                }
            }
        }
    }

    /// 发出第一条请求（不带范围的普通请求），直到拿到可用的响应。
    ///
    /// 重试规则和下载中的连接相同：限流按 `Retry-After` 等，网络错误退避
    /// 重试，404、403 这类立即失败；用的客户端已经被换掉（改了代理）时，
    /// 这次失败不计数，马上用当前的客户端重试。等待连接数名额时任务停在
    /// “等待中”；拿到名额后才取客户端，排队期间改了代理也用新的。
    async fn first_request(
        &self,
        job: &TaskJob,
        cancel: &CancellationToken,
    ) -> Result<(OpenResponse, ConnectionPermit), DownloadError> {
        let config = &self.config;
        let mut failures = 0u32;
        loop {
            let task_max = job.max_connections(&self.limiter);
            let permit = self
                .limiter
                .acquire_first(&job.server, task_max, cancel)
                .await
                .ok_or_else(cancelled)?;
            let client = self.client()?;
            let request = client.get_reqwest_client().get(&job.url);
            let failure = match send(cancel, config.stall_timeout, request).await {
                Ok(response) => {
                    match check_response(&response, 0, 0, false, &Validator::default()) {
                        Ok(accepted) => {
                            let client_revision = client.revision();
                            return Ok((
                                OpenResponse { response, accepted, client_revision },
                                permit,
                            ));
                        }
                        Err(failure) => failure,
                    }
                }
                Err(Failure::Stopped) => return Err(cancelled()),
                Err(failure) => failure,
            };
            drop(permit);
            self.retry_after_failure(job, &failure, client.revision(), &mut failures, cancel)
                .await?;
        }
    }

    /// 一次请求失败后：用的客户端已经被换掉、而且是平常会重试的失败时，不计数、
    /// 马上重试（服务器要求的等待照旧）；否则按平常的规则计数、退避或判定失败。
    async fn retry_after_failure(
        &self,
        job: &TaskJob,
        failure: &Failure,
        client_revision: u64,
        failures: &mut u32,
        cancel: &CancellationToken,
    ) -> Result<(), DownloadError> {
        if !failure.is_permanent() && is_outdated(&self.clients, client_revision) {
            tracing::debug!(
                target: observability::DOWNLOAD_TARGET,
                url = %job.url,
                reason = %failure,
                "request used an outdated network client; retrying with the current one"
            );
            let delay = failure.retry_after().unwrap_or(Duration::ZERO);
            return tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(cancelled()),
                _ = tokio::time::sleep(delay) => Ok(()),
            };
        }
        *failures += 1;
        retry_or_fail(&job.url, failure, *failures, &self.config, cancel).await
    }

    /// 大小已知：交给调度器分段下载。
    #[allow(clippy::too_many_arguments)]
    async fn segmented(
        &self,
        job: &TaskJob,
        part: &PartFile,
        total: u64,
        info: RemoteInfo,
        first: OpenResponse,
        permit: ConnectionPermit,
    ) -> Result<(), DownloadError> {
        // 能确认各次请求拿到的是同一份文件，才能多连接、断线续传；否则只用
        // 一条连接，断线从头重下。
        let resumable = info.range != RangeSupport::Unsupported
            && (info.validator.is_some() || job.sha256.is_some());
        let connections = if !resumable { Some(1) } else { job.connections };
        observability::download_started(
            &job.url,
            total,
            connections.unwrap_or_else(|| self.limiter.limits().per_task),
        );
        let ctx = Arc::new(DownloadContext::new(
            Arc::clone(&self.clients),
            &job.url,
            part.path().to_path_buf(),
            total,
            Arc::clone(&job.status),
            self.config.clone(),
            info.validator,
            job.status.cancel_token.child_token(),
        ));
        #[cfg(test)]
        {
            *job.status.last_context.lock().unwrap() = Some(Arc::clone(&ctx));
        }
        let result = Scheduler::new(
            Arc::clone(&ctx),
            connections,
            resumable,
            Arc::clone(&self.limiter),
            Arc::clone(&job.server),
            Some((first, permit)),
        )
        .run()
        .await;
        if result.is_ok() {
            tracing::debug!(
                target: observability::DOWNLOAD_TARGET,
                url = %job.url,
                peak_connections = ctx.peak_connections.load(std::sync::atomic::Ordering::Relaxed),
                "segmented download finished"
            );
        }
        result
    }

    /// 大小未知：一条连接整份下载，失败后从头重来。
    ///
    /// 重试规则与不能续传的分段下载相同：每次失败都计数（从头重下不算
    /// 进展），超过 `max_attempts` 次或遇到无法恢复的错误才判定失败。
    async fn stream(
        &self,
        job: &TaskJob,
        path: PathBuf,
        first: OpenResponse,
        permit: ConnectionPermit,
        cancel: &CancellationToken,
    ) -> Result<(), DownloadError> {
        let ctx = StreamContext {
            path,
            status: Arc::clone(&job.status),
            config: self.config.clone(),
            stop: cancel.clone(),
        };
        let config = &self.config;
        let mut next = Some((first.response, permit, first.client_revision));
        let mut failures = 0u32;
        loop {
            let (response, permit, client_revision) = match next.take() {
                Some(open) => open,
                None => {
                    let task_max = job.max_connections(&self.limiter);
                    let permit = self
                        .limiter
                        .acquire_first(&job.server, task_max, cancel)
                        .await
                        .ok_or_else(cancelled)?;
                    let client = self.client()?;
                    let request = client.get_reqwest_client().get(&job.url);
                    let checked = match send(cancel, config.stall_timeout, request).await {
                        Ok(response) => {
                            check_response(&response, 0, 0, false, &Validator::default())
                                .map(|_| response)
                        }
                        Err(failure) => Err(failure),
                    };
                    match checked {
                        Ok(response) => (response, permit, client.revision()),
                        Err(Failure::Stopped) => return Err(cancelled()),
                        Err(failure) => {
                            drop(permit);
                            self.retry_after_failure(
                                job,
                                &failure,
                                client.revision(),
                                &mut failures,
                                cancel,
                            )
                            .await?;
                            continue;
                        }
                    }
                }
            };
            let mut progressed = false;
            let result = stream_whole(&ctx, response, &mut progressed).await;
            drop(permit);
            let failure = match result {
                Ok(()) => return Ok(()),
                Err(Failure::Stopped) => return Err(cancelled()),
                Err(failure) => failure,
            };
            // 每次都从头开始，已计入的进度清零。
            if progressed {
                job.status
                    .downloaded
                    .store(0, std::sync::atomic::Ordering::Relaxed);
            }
            self.retry_after_failure(job, &failure, client_revision, &mut failures, cancel)
                .await?;
        }
    }
}

/// 一次请求失败后：无法恢复或次数用完就返回错误，否则等一会儿（可被取消）。
async fn retry_or_fail(
    url: &str,
    failure: &Failure,
    failures: u32,
    config: &SegmentConfig,
    cancel: &CancellationToken,
) -> Result<(), DownloadError> {
    if failure.is_permanent() || failures > config.max_attempts {
        let message = if failures > 1 {
            format!("{failure}; still failing after {} retries", failures - 1)
        } else {
            failure.to_string()
        };
        return Err(DownloadError::Failed { failure: failure.to_failure(), message });
    }
    observability::request_retry(url, failures, failure);
    let delay: Duration = failure
        .retry_after()
        .unwrap_or_else(|| backoff(config.retry_base_delay, config.retry_max_delay, failures));
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(cancelled()),
        _ = tokio::time::sleep(delay) => Ok(()),
    }
}

/// 下完之后：刷盘、校验 sha256（如有），再改名成目标文件。
///
/// 刷盘或校验失败、改名失败时删除临时文件，下载算作失败。
async fn settle(
    part: PartFile,
    sha256: Option<[u8; 32]>,
    status: &DownloadStatus,
) -> Result<(), DownloadError> {
    let path = part.path().to_path_buf();
    let cancel = status.cancel_token.clone();
    let checked = tokio::task::spawn_blocking(move || -> std::io::Result<Option<[u8; 32]>> {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)?;
        // 改名前刷盘：断电后不会得到一个空的目标文件。
        file.sync_all()?;
        match sha256 {
            Some(_) => hash_reader(file, &cancel).map(Some),
            None => Ok(None),
        }
    })
    .await;
    if status.cancel_token.is_cancelled() {
        part.discard();
        return Err(cancelled());
    }
    let actual = match checked {
        Ok(Ok(actual)) => actual,
        Ok(Err(err)) => {
            part.discard();
            return Err(DownloadError::Failed {
                failure: DownloadFailure::new(DownloadFailureKind::FileWrite),
                message: format!("failed to flush the downloaded file: {err}"),
            });
        }
        Err(err) => {
            part.discard();
            return Err(DownloadError::Message(format!("file check crashed: {err}")));
        }
    };
    if let (Some(expected), Some(actual)) = (sha256, actual)
        && expected != actual
    {
        part.discard();
        return Err(DownloadError::Failed {
            failure: DownloadFailure::new(DownloadFailureKind::ChecksumMismatch),
            message: format!(
                "downloaded file does not match the expected SHA-256 (expected {}, got {})",
                crate::fs::digest_to_hex(&expected),
                crate::fs::digest_to_hex(&actual)
            ),
        });
    }
    // 每次改名前确认没被取消；改名期间到来的取消等改名的结果（见 `DownloadStatus`）。
    match part.commit_guarded(|| status.begin_rename()).await {
        Ok(attempt) => {
            attempt.succeeded();
            Ok(())
        }
        Err(_) if status.cancelled() => Err(cancelled()),
        Err(err) => Err(DownloadError::Failed {
            failure: DownloadFailure::new(DownloadFailureKind::FileWrite),
            message: format!("failed to move the downloaded file into place: {err}"),
        }),
    }
}

/// 计算 sha256（阻塞读取）；`cancel` 触发时中途放弃，返回 `Interrupted`。
pub(super) fn hash_reader(
    mut reader: impl std::io::Read,
    cancel: &CancellationToken,
) -> std::io::Result<[u8; 32]> {
    let mut digest = Sha256::new();
    let mut buffer = vec![0u8; 256 * 1024];
    loop {
        if cancel.is_cancelled() {
            return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "download cancelled"));
        }
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(digest.finalize().into())
}

/// 磁盘上已有的文件和 `expected` 是否一致；读不了当作不一致。
pub(super) async fn file_matches(path: PathBuf, expected: [u8; 32]) -> bool {
    tokio::task::spawn_blocking(move || {
        std::fs::File::open(&path)
            .and_then(|file| hash_reader(file, &CancellationToken::new()))
            .is_ok_and(|actual| actual == expected)
    })
    .await
    .unwrap_or(false)
}
