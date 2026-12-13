//! 更新文件下载模块。
//!
//! 文件交给全局下载管理器下载（发起方标识 [`UPDATE_ORIGIN`]），和其他下载一样
//! 显示在下载任务列表里、可以在那里取消。这里只决定用哪个来源。
//! 主要入口为 [`download_update_file_without_events`]。
//!
//! # 下载源回退
//!
//! 镜像地址与主地址描述同一个发布产物，因此按顺序尝试：
//! - 后面还有来源时，任务开始后 [`PRIMARY_START_TIMEOUT`] 内还没开始下载（没收到
//!   响应、在重试前的等待里、在排队等连接数），就取消它、换下一个来源。
//! - 已经开始下载后出错，按下载引擎平常的重试和续传，最后失败了再换下一个来源。
//! - 除了用户取消和本地写文件失败，其他失败（服务器错误、限流、网络、sha256
//!   不一致、文件中途变化等）都换下一个来源。
//! - 换源时上一个来源的任务从列表里清除，列表里只留正在下的那个；最后一个
//!   来源也失败时，它和其他下载一样留在列表里。
//! - 用户取消时停止，不再试其他来源，返回 [`UpdateDownloadOutcome::Cancelled`]。
//!
//! # 错误处理
//!
//! 失败返回 `Err(String)`（合并各来源的失败原因），并通过 `observability` 模块
//! 记录结构化日志。取消不算失败。

use std::path::{Path, PathBuf};
use std::time::Duration;

use sealantern_contract::download::DownloadConflictPolicy;
use sealantern_contract::update::UpdateDownloadOutcome;
use sealantern_infra::download::{
    DownloadFailureKind, DownloadManager, DownloadSnapshot, DownloadSpec,
};
use uuid::Uuid;

use crate::observability;

/// 更新下载任务的发起方标识。
pub const UPDATE_ORIGIN: &str = "update";

/// 后面还有来源时，一个来源的任务必须在这个时长内开始下载，否则换下一个来源。
///
/// 取值依据：实测 GitHub 的首字节时间约 2.2 秒，CNB 约 0.3–0.6 秒，而网络层
/// 连接超时为 15 秒。取 5 秒既给正常慢速留出余量，又避免 GitHub 挂起时让用户
/// 干等 15 秒。
///
/// 若后续 `update_download_mirror_used` 记录的失败原因长期以超时为主，说明该
/// 阈值偏紧，可考虑放宽或改为可配置项。
const PRIMARY_START_TIMEOUT: Duration = Duration::from_secs(5);

/// 从 URL 提取文件名
pub fn file_name_from_url(url: &str) -> String {
    let candidate = url.rsplit('/').next().unwrap_or("update");
    let candidate = candidate.split('?').next().unwrap_or("update");
    let candidate = candidate.split('#').next().unwrap_or("update");
    if candidate.trim().is_empty() {
        "update".to_string()
    } else {
        candidate.to_string()
    }
}

/// 下载更新文件 (不包含 Tauri 事件发送)
///
/// `expected_hash` 是 sha256（64 位十六进制）；给出时下载完校验，缓存目录里
/// 已有一致的文件时直接用。返回已下载（文件路径）或已取消；失败返回错误。
pub async fn download_update_file_without_events(
    url: String,
    mirror_url: Option<String>,
    expected_hash: Option<String>,
    cache_dir: PathBuf,
) -> Result<UpdateDownloadOutcome, String> {
    download_from_sources(
        DownloadManager::instance(),
        &url,
        mirror_url.as_deref(),
        expected_hash.as_deref(),
        &cache_dir,
        PRIMARY_START_TIMEOUT,
    )
    .await
}

/// 依次尝试各来源。`start_timeout` 见 [`PRIMARY_START_TIMEOUT`]（测试里调短）。
async fn download_from_sources(
    manager: &DownloadManager,
    url: &str,
    mirror_url: Option<&str>,
    expected_hash: Option<&str>,
    cache_dir: &Path,
    start_timeout: Duration,
) -> Result<UpdateDownloadOutcome, String> {
    observability::update_download_started(url);

    std::fs::create_dir_all(cache_dir).map_err(|error| {
        let message = format!("Failed to create cache directory: {error}");
        observability::update_download_failed(url, &message);
        message
    })?;
    let file_path = cache_dir.join(file_name_from_url(url));

    let sources = build_download_sources(url, mirror_url);
    let mut failures: Vec<String> = Vec::new();
    for (index, source) in sources.iter().copied().enumerate() {
        if let Some(previous) = failures.last() {
            observability::update_download_mirror_used(url, source, previous);
        }
        let has_next = index + 1 < sources.len();
        let timeout = has_next.then_some(start_timeout);

        match try_source(manager, source, &file_path, expected_hash, timeout).await {
            Attempt::Completed => {
                let path = file_path.to_string_lossy().to_string();
                if expected_hash.is_some() {
                    observability::update_hash_verified(&path);
                }
                observability::update_download_completed(&path);
                return Ok(UpdateDownloadOutcome::Downloaded { file_path: path });
            }
            Attempt::Cancelled => return Ok(UpdateDownloadOutcome::Cancelled),
            Attempt::Failed { reason, try_next, task } => {
                failures.push(format!("{source}: {reason}"));
                if !try_next {
                    break;
                }
                // 换源时清掉这个来源的任务；最后一个来源的任务留在列表里。
                if has_next && let Some(id) = task {
                    manager.clear(id).await.ok();
                }
            }
        }
    }

    // 来源总以主地址开头，每个来源要么直接返回、要么记下一条失败，这里不会为空。
    let message = failures.join("; ");
    observability::update_download_failed(url, &message);
    Err(message)
}

/// 一个来源的结果。
#[derive(Debug)]
enum Attempt {
    Completed,
    /// 用户取消了这个来源的任务。
    Cancelled,
    Failed {
        reason: String,
        /// 换下一个来源有没有意义（本地写文件失败时没有）。
        try_next: bool,
        /// 这个来源的任务；创建任务就失败时没有。
        task: Option<Uuid>,
    },
}

/// 用一个来源下载，等任务结束。
///
/// 给了 `start_timeout` 时，任务在这个时长内还没开始下载就取消它，当成失败。
async fn try_source(
    manager: &DownloadManager,
    url: &str,
    file_path: &Path,
    expected_hash: Option<&str>,
    start_timeout: Option<Duration>,
) -> Attempt {
    let created = manager
        .create(DownloadSpec {
            url: url.to_string(),
            save_path: file_path.to_path_buf(),
            connections: None,
            // 上一次没结束的更新任务占着路径时取消它；已有一致的文件直接用。
            on_conflict: DownloadConflictPolicy::Replace,
            origin: UPDATE_ORIGIN.to_string(),
            sha256: expected_hash.map(str::to_string),
        })
        .await;
    let task = match created {
        Ok(task) => task,
        Err(error) => {
            return Attempt::Failed {
                reason: error.to_string(),
                try_next: true,
                task: None,
            };
        }
    };
    let id = task.id;
    let status = task.status;

    if let Some(timeout) = start_timeout {
        let in_time = tokio::select! {
            _ = status.finished() => true,
            _ = tokio::time::sleep(timeout) => status.snapshot().await.started,
        };
        if !in_time {
            // 取消时可能刚好下完（正在改名），那就按它最终的结果算。
            let last = manager.cancel(id).await;
            if !last.as_ref().is_some_and(is_completed) {
                return Attempt::Failed {
                    reason: format!("download did not start within {}s", timeout.as_secs_f32()),
                    try_next: true,
                    task: Some(id),
                };
            }
        }
    }

    status.finished().await;
    attempt_from(&status.snapshot().await, id, file_path, expected_hash)
}

/// 任务结束后，按它的结果归类：完成、被取消，或失败（本地写文件失败时
/// 换来源没有意义，其他失败都换下一个来源）。
fn attempt_from(
    snapshot: &DownloadSnapshot,
    id: Uuid,
    file_path: &Path,
    expected_hash: Option<&str>,
) -> Attempt {
    if is_completed(snapshot) {
        return Attempt::Completed;
    }
    let reason = snapshot
        .error
        .clone()
        .unwrap_or_else(|| "download failed".to_string());
    let kind = snapshot.failure.map(|failure| failure.kind);
    if kind == Some(DownloadFailureKind::ChecksumMismatch) {
        observability::update_hash_mismatch(
            &file_path.to_string_lossy(),
            expected_hash.unwrap_or_default(),
            &reason,
        );
    }
    match kind {
        Some(DownloadFailureKind::Cancelled) => Attempt::Cancelled,
        Some(DownloadFailureKind::FileWrite) => {
            Attempt::Failed { reason, try_next: false, task: Some(id) }
        }
        _ => Attempt::Failed { reason, try_next: true, task: Some(id) },
    }
}

fn is_completed(snapshot: &DownloadSnapshot) -> bool {
    snapshot.is_finished && snapshot.failure.is_none()
}

/// 按尝试顺序组装下载来源：主地址在前，镜像在后。
///
/// 镜像地址与主地址相同时只保留一个，避免对同一地址重复下载。
fn build_download_sources<'a>(primary: &'a str, mirror: Option<&'a str>) -> Vec<&'a str> {
    let mirror = mirror
        .map(str::trim)
        .filter(|value| !value.is_empty() && *value != primary);
    std::iter::once(primary).chain(mirror).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_put_primary_first() {
        let sources =
            build_download_sources("https://primary/app.msi", Some("https://mirror/app.msi"));
        assert_eq!(sources, ["https://primary/app.msi", "https://mirror/app.msi"]);
    }

    #[test]
    fn sources_collapse_when_mirror_equals_primary() {
        // 同一地址只应下载一次。
        let sources = build_download_sources("https://same/app.msi", Some("https://same/app.msi"));
        assert_eq!(sources, ["https://same/app.msi"]);
    }

    #[test]
    fn sources_ignore_missing_or_blank_mirror() {
        let url = "https://primary/app.msi";

        assert_eq!(build_download_sources(url, None).len(), 1);
        assert_eq!(build_download_sources(url, Some("")).len(), 1);
        assert_eq!(build_download_sources(url, Some("   ")).len(), 1);
    }

    #[test]
    fn sources_trim_mirror_before_comparing() {
        // 带空白的镜像地址应被 trim 后参与比较与使用。
        let sources =
            build_download_sources("https://same/app.msi", Some("  https://same/app.msi "));
        assert_eq!(sources.len(), 1);
    }

    #[test]
    fn file_name_strips_query_and_fragment() {
        assert_eq!(file_name_from_url("https://h/a/app.msi?x=1#y"), "app.msi");
        assert_eq!(file_name_from_url("https://h/a/"), "update");
    }
}

/// 换源的场景测试：起本地 HTTP 服务器，默认跳过。
///
/// 手动运行：`cargo test -p sealantern-feature update::download::scenarios -- --ignored`
#[cfg(test)]
mod scenarios {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use sealantern_infra::net::{ClientConfig, NetClient};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    /// 测试里调短的“开始下载”时限。
    const SHORT_START: Duration = Duration::from_millis(500);

    /// 本地服务器对每个请求的回答方式。
    #[derive(Clone)]
    enum Reply {
        /// 收下请求，一直不回答。
        Silent,
        /// 返回 404。
        NotFound,
        /// 等一会儿再返回这份内容（200，不支持 Range）。
        Body { data: Arc<Vec<u8>>, delay: Duration },
    }

    /// 很小的本地 HTTP 服务器：每个连接一个请求，按 [`Reply`] 回答，记下请求数。
    struct Server {
        url: String,
        requests: Arc<AtomicUsize>,
    }

    impl Server {
        async fn start(reply: Reply) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let url = format!("http://{}/SeaLantern-setup.exe", listener.local_addr().unwrap());
            let requests = Arc::new(AtomicUsize::new(0));
            let counter = Arc::clone(&requests);
            tokio::spawn(async move {
                loop {
                    let Ok((mut socket, _)) = listener.accept().await else {
                        return;
                    };
                    counter.fetch_add(1, Ordering::SeqCst);
                    let reply = reply.clone();
                    tokio::spawn(async move {
                        read_request(&mut socket).await;
                        match reply {
                            Reply::Silent => {
                                // 连接保持打开，直到对方断开。
                                let mut buf = [0u8; 1024];
                                while matches!(socket.read(&mut buf).await, Ok(n) if n > 0) {}
                            }
                            Reply::NotFound => {
                                let head = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                                socket.write_all(head.as_bytes()).await.ok();
                            }
                            Reply::Body { data, delay } => {
                                tokio::time::sleep(delay).await;
                                let head = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nAccept-Ranges: none\r\nConnection: close\r\n\r\n",
                                    data.len()
                                );
                                socket.write_all(head.as_bytes()).await.ok();
                                socket.write_all(&data).await.ok();
                            }
                        }
                        socket.shutdown().await.ok();
                    });
                }
            });
            Self { url, requests }
        }

        fn requests(&self) -> usize {
            self.requests.load(Ordering::SeqCst)
        }
    }

    /// 读到请求头结束为止。
    async fn read_request(socket: &mut tokio::net::TcpStream) {
        let mut request = Vec::new();
        let mut buf = [0u8; 1024];
        while !request.windows(4).any(|window| window == b"\r\n\r\n") {
            match socket.read(&mut buf).await {
                Ok(0) | Err(_) => return,
                Ok(n) => request.extend_from_slice(&buf[..n]),
            }
        }
    }

    fn payload() -> Arc<Vec<u8>> {
        Arc::new((0..200_000_u32).map(|value| (value % 251) as u8).collect())
    }

    fn body(data: &Arc<Vec<u8>>) -> Reply {
        Reply::Body {
            data: Arc::clone(data),
            delay: Duration::ZERO,
        }
    }

    fn manager() -> DownloadManager {
        DownloadManager::new(NetClient::from_config(&ClientConfig::default()).expect("client"))
    }

    async fn run(
        manager: &DownloadManager,
        primary: &Server,
        mirror: Option<&Server>,
        sha256: Option<&str>,
        dir: &Path,
    ) -> Result<UpdateDownloadOutcome, String> {
        download_from_sources(
            manager,
            &primary.url,
            mirror.map(|server| server.url.as_str()),
            sha256,
            dir,
            SHORT_START,
        )
        .await
    }

    /// 列表里的更新任务：(保存路径, 是否完成, 失败类别)。
    async fn update_tasks(
        manager: &DownloadManager,
    ) -> Vec<(PathBuf, bool, Option<DownloadFailureKind>)> {
        let list = manager.list(Some(UPDATE_ORIGIN)).await.expect("list");
        list.into_iter()
            .map(|(_, snap)| {
                (snap.save_path.clone(), is_completed(&snap), snap.failure.map(|f| f.kind))
            })
            .collect()
    }

    fn assert_downloaded(outcome: Result<UpdateDownloadOutcome, String>, data: &[u8]) {
        match outcome {
            Ok(UpdateDownloadOutcome::Downloaded { file_path }) => {
                assert_eq!(std::fs::read(&file_path).expect("read file"), data);
            }
            other => panic!("expected downloaded, got {other:?}"),
        }
    }

    #[tokio::test]
    #[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-feature update::download::scenarios -- --ignored"]
    async fn silent_primary_switches_to_mirror_after_start_timeout() {
        let data = payload();
        let primary = Server::start(Reply::Silent).await;
        let mirror = Server::start(body(&data)).await;
        let dir = tempfile::tempdir().expect("temp dir");
        let manager = manager();

        let started = std::time::Instant::now();
        let outcome = run(&manager, &primary, Some(&mirror), None, dir.path()).await;

        assert_downloaded(outcome, &data);
        assert!(started.elapsed() >= SHORT_START);
        assert_eq!(mirror.requests(), 1);
        // 被取消的主地址任务清掉了，只留镜像的。
        let tasks = update_tasks(&manager).await;
        assert_eq!(tasks.len(), 1, "{tasks:?}");
        assert!(tasks[0].1);
    }

    #[tokio::test]
    #[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-feature update::download::scenarios -- --ignored"]
    async fn missing_primary_switches_to_mirror() {
        let data = payload();
        let primary = Server::start(Reply::NotFound).await;
        let mirror = Server::start(body(&data)).await;
        let dir = tempfile::tempdir().expect("temp dir");
        let manager = manager();

        let outcome = run(&manager, &primary, Some(&mirror), None, dir.path()).await;

        assert_downloaded(outcome, &data);
        // 失败的主地址任务也清掉了。
        let tasks = update_tasks(&manager).await;
        assert_eq!(tasks.len(), 1, "{tasks:?}");
        assert!(tasks[0].1);
    }

    #[tokio::test]
    #[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-feature update::download::scenarios -- --ignored"]
    async fn checksum_mismatch_switches_to_mirror() {
        let data = payload();
        let tampered = Arc::new(vec![7u8; 1000]);
        let primary = Server::start(body(&tampered)).await;
        let mirror = Server::start(body(&data)).await;
        let dir = tempfile::tempdir().expect("temp dir");
        let manager = manager();
        let sha256 = sealantern_infra::fs::sha256_hex(data.as_slice());

        let outcome = run(&manager, &primary, Some(&mirror), Some(&sha256), dir.path()).await;

        assert_downloaded(outcome, &data);
        let tasks = update_tasks(&manager).await;
        assert_eq!(tasks.len(), 1, "{tasks:?}");
    }

    #[tokio::test]
    #[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-feature update::download::scenarios -- --ignored"]
    async fn matching_cached_file_is_reused() {
        let data = payload();
        let primary = Server::start(body(&data)).await;
        let dir = tempfile::tempdir().expect("temp dir");
        std::fs::write(dir.path().join("SeaLantern-setup.exe"), data.as_slice()).expect("write");
        let manager = manager();
        let sha256 = sealantern_infra::fs::sha256_hex(data.as_slice());

        let outcome = run(&manager, &primary, None, Some(&sha256), dir.path()).await;

        assert_downloaded(outcome, &data);
        assert_eq!(primary.requests(), 0);
    }

    #[tokio::test]
    #[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-feature update::download::scenarios -- --ignored"]
    async fn cancelling_stops_without_trying_the_mirror() {
        let data = payload();
        let primary = Server::start(Reply::Silent).await;
        let mirror = Server::start(body(&data)).await;
        let dir = tempfile::tempdir().expect("temp dir");
        let manager = Arc::new(manager());

        let canceller = Arc::clone(&manager);
        tokio::spawn(async move {
            // 在“开始下载”时限之内，像用户在面板里那样取消。
            tokio::time::sleep(SHORT_START / 4).await;
            for (id, _) in canceller.list(Some(UPDATE_ORIGIN)).await.expect("list") {
                canceller.cancel(id).await;
            }
        });
        let outcome = run(&manager, &primary, Some(&mirror), None, dir.path()).await;

        assert_eq!(outcome, Ok(UpdateDownloadOutcome::Cancelled));
        assert_eq!(mirror.requests(), 0);
        // 取消的任务和其他下载一样留在列表里。
        let tasks = update_tasks(&manager).await;
        assert_eq!(tasks.len(), 1, "{tasks:?}");
        assert_eq!(tasks[0].2, Some(DownloadFailureKind::Cancelled));
    }

    #[tokio::test]
    #[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-feature update::download::scenarios -- --ignored"]
    async fn without_mirror_a_slow_primary_is_not_cut_off() {
        let data = payload();
        let primary = Server::start(Reply::Body {
            data: Arc::clone(&data),
            delay: SHORT_START * 2,
        })
        .await;
        let dir = tempfile::tempdir().expect("temp dir");
        let manager = manager();

        let outcome = run(&manager, &primary, None, None, dir.path()).await;

        assert_downloaded(outcome, &data);
        assert_eq!(primary.requests(), 1);
    }

    #[tokio::test]
    #[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-feature update::download::scenarios -- --ignored"]
    async fn last_source_failure_stays_in_the_list() {
        let primary = Server::start(Reply::NotFound).await;
        let mirror = Server::start(Reply::NotFound).await;
        let dir = tempfile::tempdir().expect("temp dir");
        let manager = manager();

        let outcome = run(&manager, &primary, Some(&mirror), None, dir.path()).await;

        let error = outcome.expect_err("both sources fail");
        assert!(error.contains(&primary.url) && error.contains(&mirror.url), "{error}");
        let tasks = update_tasks(&manager).await;
        assert_eq!(tasks.len(), 1, "{tasks:?}");
        assert_eq!(tasks[0].2, Some(DownloadFailureKind::NotFound));
    }
}
