//! 下载的端到端场景测试：对着本地测试服务器下载，校验文件内容和最终状态。
//!
//! 每个测试都要起本地 HTTP 服务器并等真实的网络往返，默认跳过（不进 CI）。
//! 改了下载代码后手动运行：
//!
//! ```text
//! cargo test -p sealantern-infra download::scenarios -- --ignored
//! ```

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use sealantern_contract::download::{DownloadConflictPolicy, DownloadConnectionLimits};

use crate::download::config::SegmentConfig;
use crate::download::connection::DownloadContext;
use crate::download::error::{DownloadFailure, DownloadFailureKind};
use crate::download::manager::{DownloadManager, DownloadSpec};
use crate::download::status::{DownloadSnapshot, DownloadStatus};
use crate::download::test_server::{self, ServerConfig, TestServer};
use crate::net::{ClientConfig, NetClient, TimeoutPolicy};

const KIB: usize = 1024;
const MIB: usize = 1024 * KIB;

/// 测试用的调度参数：段更小、退避和超时更短。
fn test_config() -> SegmentConfig {
    SegmentConfig {
        min_segment_size: 64 * KIB as u64,
        max_attempts: 6,
        retry_base_delay: Duration::from_millis(20),
        retry_max_delay: Duration::from_millis(200),
        growth_cooldown: Duration::from_millis(50),
        max_growth_cooldown: Duration::from_millis(300),
        max_growth_probes: 3,
        stall_timeout: Duration::from_millis(500),
    }
}

/// 可校验的伪随机内容（避免全零文件掩盖错位写入）。
fn payload(len: usize) -> Vec<u8> {
    payload_seeded(len, 0x1234_5678)
}

/// 指定种子的伪随机内容，用来模拟服务器上换了一份文件。
fn payload_seeded(len: usize, seed: u32) -> Vec<u8> {
    let mut state = seed;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state >> 24) as u8
        })
        .collect()
}

/// 每个测试一个空目录，目标文件放在里面；结束时整个删掉。
struct TempFile {
    dir: PathBuf,
    path: PathBuf,
}

impl TempFile {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("sl-download-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("server.jar");
        Self { dir, path }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    /// 目录里剩下的下载临时文件。
    fn parts(&self) -> Vec<PathBuf> {
        std::fs::read_dir(&self.dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                let name = path.file_name().unwrap().to_string_lossy();
                name.starts_with("server.jar.") && name.ends_with(".part")
            })
            .collect()
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn manager_with(config: SegmentConfig, client_config: ClientConfig) -> DownloadManager {
    let client = NetClient::from_config(&client_config).unwrap();
    DownloadManager::with_config(Box::new(move || Ok(client.clone())), config)
}

fn spec(server: &TestServer, threads: usize, file: &TempFile) -> DownloadSpec {
    DownloadSpec {
        url: server.url.clone(),
        save_path: file.path().to_path_buf(),
        connections: Some(threads),
        on_conflict: DownloadConflictPolicy::Overwrite,
        origin: "test".into(),
        sha256: None,
    }
}

/// 启动下载，返回状态句柄。
async fn start_download(
    server: &TestServer,
    threads: usize,
    config: SegmentConfig,
    file: &TempFile,
) -> Arc<DownloadStatus> {
    start_spec(manager_with(config, ClientConfig::default()), spec(server, threads, file)).await
}

async fn start_spec(manager: DownloadManager, spec: DownloadSpec) -> Arc<DownloadStatus> {
    manager
        .create(spec)
        .await
        .expect("download should start")
        .status
}

/// 最近一轮分段下载的上下文（文件大小未知时没有）。
fn last_context(status: &DownloadStatus) -> Option<Arc<DownloadContext>> {
    status.last_context.lock().unwrap().clone()
}

/// 等到没下完的临时文件被删除（删除在任务结束后的收尾里进行）。
async fn wait_removed(file: &TempFile) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !file.parts().is_empty() {
        assert!(Instant::now() < deadline, "没下完的临时文件应被删除");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn wait_finished(status: &DownloadStatus, limit: Duration) -> DownloadSnapshot {
    let deadline = Instant::now() + limit;
    loop {
        let snap = status.snapshot().await;
        if snap.is_finished {
            return snap;
        }
        assert!(Instant::now() < deadline, "下载在 {limit:?} 内没有结束");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// 完成后各段都已写完，首尾相接铺满整个文件。
fn assert_segments_cover_file(snap: &DownloadSnapshot) {
    let segments = &snap.segments;
    assert!(!segments.is_empty(), "分段下载应给出各段进度");
    assert_eq!(segments[0].start, 0, "{segments:?}");
    assert_eq!(segments.last().unwrap().end, snap.total_size, "{segments:?}");
    for pair in segments.windows(2) {
        assert_eq!(pair[0].end, pair[1].start, "各段应首尾相接: {segments:?}");
    }
    assert!(
        segments.iter().all(|seg| seg.done && !seg.active),
        "完成后每段都应写完: {segments:?}"
    );
}

/// 检查一个完成的分段下载：没有错误、进度恰好等于总大小、内容一致、
/// 没留下临时文件、连接数不超过上限。返回客户端同时存活连接数的峰值。
async fn assert_downloaded(
    status: &DownloadStatus,
    file: &TempFile,
    threads: usize,
    expected: &[u8],
) -> usize {
    let snap = wait_finished(status, Duration::from_secs(30)).await;
    assert_eq!(snap.error, None, "下载不应失败");
    assert_eq!(snap.downloaded, snap.total_size, "进度应恰好等于总大小");
    assert_segments_cover_file(&snap);
    let written = std::fs::read(file.path()).unwrap();
    assert!(written == expected, "文件内容与源不一致");
    assert!(file.parts().is_empty(), "完成后临时文件应已改名");
    let peak = last_context(status)
        .expect("应走分段下载")
        .peak_connections
        .load(Ordering::SeqCst);
    assert!(peak <= threads, "客户端同时连接数 {peak} 超过上限 {threads}");
    peak
}

/// 下载完成并校验，返回客户端同时存活连接数的峰值。
async fn download_ok(server: &TestServer, threads: usize, config: SegmentConfig) -> usize {
    download_ok_with(server, threads, config, &server.data).await
}

/// 同 `download_ok`，但校验下到的内容等于 `expected`（服务器中途换了文件时用）。
async fn download_ok_with(
    server: &TestServer,
    threads: usize,
    config: SegmentConfig,
    expected: &[u8],
) -> usize {
    let file = TempFile::new();
    let status = start_download(server, threads, config, &file).await;
    assert_downloaded(&status, &file, threads, expected).await
}

/// 下载失败，返回诊断文本和结构化原因。
async fn download_err(
    server: &TestServer,
    threads: usize,
    config: SegmentConfig,
) -> (String, DownloadFailure) {
    let file = TempFile::new();
    let status = start_download(server, threads, config, &file).await;
    let snap = wait_finished(&status, Duration::from_secs(30)).await;
    wait_removed(&file).await;
    assert!(!file.path().exists(), "没下完时不应出现目标文件");
    (snap.error.expect("下载应失败"), snap.failure.expect("失败应带结构化原因"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-infra download::scenarios -- --ignored"]
async fn grows_to_multiple_connections_and_writes_intact_file() {
    let server = TestServer::start(
        payload(4 * MIB),
        ServerConfig {
            chunk_delay: Duration::from_millis(1),
            ..Default::default()
        },
    )
    .await;
    let peak = download_ok(&server, 8, test_config()).await;
    assert!(peak > 1, "应逐步建立多条连接，峰值 {peak}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-infra download::scenarios -- --ignored"]
async fn snapshot_reports_separate_segments_while_downloading() {
    let server = TestServer::start(
        payload(4 * MIB),
        ServerConfig {
            chunk_delay: Duration::from_millis(2),
            ..Default::default()
        },
    )
    .await;
    let file = TempFile::new();
    let status = start_download(&server, 8, test_config(), &file).await;

    let deadline = Instant::now() + Duration::from_secs(30);
    let mut most_segments = 0;
    loop {
        let snap = status.snapshot().await;
        // 各段按起点排序、互不重叠、都在文件内。
        for pair in snap.segments.windows(2) {
            assert!(pair[0].end <= pair[1].start, "各段应有序且不重叠: {:?}", snap.segments);
        }
        for seg in &snap.segments {
            assert!(seg.start < seg.end && seg.end <= snap.total_size, "{seg:?}");
        }
        most_segments = most_segments.max(snap.segments.len());
        if snap.is_finished {
            assert_eq!(snap.error, None);
            break;
        }
        assert!(Instant::now() < deadline, "下载没有按时结束");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(most_segments > 1, "多连接下载过程中应出现多段，最多 {most_segments} 段");
}

#[tokio::test]
#[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-infra download::scenarios -- --ignored"]
async fn small_file_uses_a_single_request() {
    let server = TestServer::start(payload(100 * KIB), ServerConfig::default()).await;
    let peak = download_ok(&server, 8, test_config()).await;
    assert_eq!(peak, 1);
    assert_eq!(server.requests(), 1, "第一条请求就是下载本身，没有单独的探测");
}

#[tokio::test]
#[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-infra download::scenarios -- --ignored"]
async fn task_is_waiting_until_the_first_response_arrives() {
    let server = TestServer::start(
        payload(256 * KIB),
        ServerConfig {
            throttle_first: 2,
            retry_after: Some(1),
            ..Default::default()
        },
    )
    .await;
    let file = TempFile::new();
    let status = start_download(&server, 4, test_config(), &file).await;
    let snap = status.snapshot().await;
    assert!(!snap.started && !snap.is_finished, "创建后立刻返回，任务在等待中");
    assert!(file.parts().is_empty(), "收到第一条响应前不建临时文件");
    let started = Instant::now();
    let snap = wait_finished(&status, Duration::from_secs(10)).await;
    assert_eq!(snap.error, None);
    assert!(
        started.elapsed() >= Duration::from_millis(1900),
        "第一条请求被限流也按 Retry-After 等"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-infra download::scenarios -- --ignored"]
async fn concurrency_limit_rejections_are_absorbed() {
    // 服务器最多同时服务 2 个请求，超出返回 429；任务不应因此失败。
    let server = TestServer::start(
        payload(4 * MIB),
        ServerConfig {
            max_concurrent: Some(2),
            chunk_delay: Duration::from_millis(1),
            ..Default::default()
        },
    )
    .await;
    download_ok(&server, 8, test_config()).await;
    assert!(server.stats.rejected.load(Ordering::SeqCst) > 0, "应触发过并发限制");
    assert!(server.stats.max_served.load(Ordering::SeqCst) <= 2);
}

#[tokio::test]
#[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-infra download::scenarios -- --ignored"]
async fn throttled_first_request_is_retried() {
    let server = TestServer::start(
        payload(512 * KIB),
        ServerConfig {
            throttle_first: 3,
            retry_after: Some(0),
            ..Default::default()
        },
    )
    .await;
    download_ok(&server, 8, test_config()).await;
    assert!(server.requests() >= 4, "三次限流后第四次成功");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-infra download::scenarios -- --ignored"]
async fn random_disconnects_resume_from_breakpoint() {
    let server = TestServer::start(
        payload(3 * MIB),
        ServerConfig {
            disconnect_rate: 0.5,
            seed: 7,
            ..Default::default()
        },
    )
    .await;
    download_ok(&server, 6, test_config()).await;
    assert!(server.stats.faults.load(Ordering::SeqCst) > 0, "应注入过断开");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-infra download::scenarios -- --ignored"]
async fn stalled_connections_are_abandoned_and_resumed() {
    let server = TestServer::start(
        payload(2 * MIB),
        ServerConfig {
            stall_first: 1,
            stall_rate: 0.3,
            seed: 11,
            chunk_delay: Duration::from_millis(1),
            ..Default::default()
        },
    )
    .await;
    download_ok(&server, 4, test_config()).await;
    assert!(server.stats.faults.load(Ordering::SeqCst) > 0, "应注入过卡住");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-infra download::scenarios -- --ignored"]
async fn partial_ranges_are_continued_without_waiting() {
    // 服务器每次只返回 128 KiB：读满算正常结束，马上请求剩下的，不退避、不算失败。
    // 第一条请求拿到完整文件；后开的连接每次只拿到一部分。
    let server = TestServer::start(
        payload(2 * MIB),
        ServerConfig {
            max_range_len: Some(128 * KIB),
            chunk_delay: Duration::from_millis(4),
            ..Default::default()
        },
    )
    .await;
    let mut config = test_config();
    config.retry_base_delay = Duration::from_secs(5);
    config.retry_max_delay = Duration::from_secs(5);
    config.max_attempts = 1;
    let started = Instant::now();
    download_ok(&server, 4, config).await;
    assert!(started.elapsed() < Duration::from_secs(4), "部分区间不应触发退避");
    assert!(
        server.stats.partial_responses.load(Ordering::SeqCst) > 0,
        "应出现过只返回一部分的响应"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-infra download::scenarios -- --ignored"]
async fn range_ignored_at_offsets_falls_back_to_one_connection() {
    let server = TestServer::start(
        payload(2 * MIB),
        ServerConfig {
            ignore_range_offsets: true,
            chunk_delay: Duration::from_millis(1),
            ..Default::default()
        },
    )
    .await;
    download_ok(&server, 8, test_config()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-infra download::scenarios -- --ignored"]
async fn unstated_range_support_is_tried_then_dropped() {
    // 服务器没写是否支持分段，其实不支持：试开第二条连接被拒后退回单连接。
    let server = TestServer::start(
        payload(2 * MIB),
        ServerConfig {
            supports_range: false,
            advertise_ranges: false,
            chunk_delay: Duration::from_millis(1),
            ..Default::default()
        },
    )
    .await;
    let peak = download_ok(&server, 8, test_config()).await;
    assert!(server.requests() >= 2, "应试过第二条连接");
    assert!(peak <= 2);
}

#[tokio::test]
#[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-infra download::scenarios -- --ignored"]
async fn server_without_range_restarts_from_scratch() {
    let server = TestServer::start(
        payload(MIB),
        ServerConfig {
            supports_range: false,
            disconnect_first: 2,
            ..Default::default()
        },
    )
    .await;
    // assert_downloaded 同时校验了进度没有因重下而重复累计。
    let peak = download_ok(&server, 8, test_config()).await;
    assert_eq!(peak, 1, "写明不支持分段时只用一条连接");
    assert_eq!(server.requests(), 3, "两次中断，每次从头重下");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-infra download::scenarios -- --ignored"]
async fn without_validators_or_hash_only_one_connection_is_used() {
    // 没有 ETag、任务也没带哈希：无法确认各次请求是同一份文件，只用一条连接，
    // 断线从头重下。
    let server = TestServer::start(
        payload(2 * MIB),
        ServerConfig {
            validators: false,
            disconnect_first: 1,
            chunk_delay: Duration::from_millis(1),
            ..Default::default()
        },
    )
    .await;
    let peak = download_ok(&server, 8, test_config()).await;
    assert_eq!(peak, 1);
    assert_eq!(server.requests(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-infra download::scenarios -- --ignored"]
async fn a_hash_allows_multiple_connections_without_validators() {
    let data = payload(4 * MIB);
    let server = TestServer::start(
        data.clone(),
        ServerConfig {
            validators: false,
            chunk_delay: Duration::from_millis(1),
            ..Default::default()
        },
    )
    .await;
    let file = TempFile::new();
    let mut spec = spec(&server, 8, &file);
    spec.sha256 = Some(crate::fs::sha256_hex(&data));
    let status = start_spec(manager_with(test_config(), ClientConfig::default()), spec).await;
    let peak = assert_downloaded(&status, &file, 8, &data).await;
    assert!(peak > 1, "有哈希兜底时照常多连接");
}

#[tokio::test]
#[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-infra download::scenarios -- --ignored"]
async fn permanent_error_fails_without_retrying() {
    // 第一条请求就失败时也返回任务，宿主从同一处拿到结构化原因。
    let server = TestServer::start(
        payload(512 * KIB),
        ServerConfig {
            status_always: Some(404),
            ..Default::default()
        },
    )
    .await;
    let (error, failure) = download_err(&server, 8, test_config()).await;
    assert!(error.contains("404"), "错误信息应包含真实状态码: {error}");
    assert_eq!(failure, DownloadFailure::from_http_status(404));
    assert_eq!(server.requests(), 1, "404 不应重试");
}

#[tokio::test]
#[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-infra download::scenarios -- --ignored"]
async fn persistent_throttling_reports_rate_limit() {
    let server = TestServer::start(
        payload(512 * KIB),
        ServerConfig {
            throttle_first: usize::MAX,
            ..Default::default()
        },
    )
    .await;
    let (error, failure) = download_err(&server, 8, test_config()).await;
    assert!(error.contains("rate limited") && error.contains("429"), "应说明是限流: {error}");
    assert_eq!(failure, DownloadFailure::from_http_status(429));
    assert!(!error.contains("Range"), "不应再误报为 Range 问题: {error}");
}

#[tokio::test]
#[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-infra download::scenarios -- --ignored"]
async fn cancel_stops_the_download() {
    let server = TestServer::start(
        payload(4 * MIB),
        ServerConfig {
            chunk_delay: Duration::from_millis(20),
            ..Default::default()
        },
    )
    .await;
    let file = TempFile::new();
    let status = start_download(&server, 4, test_config(), &file).await;
    // 等开始传输、下了一些之后再取消。
    let deadline = Instant::now() + Duration::from_secs(10);
    while status.snapshot().await.downloaded == 0 {
        assert!(Instant::now() < deadline, "下载没有开始");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    status.cancel();
    let snap = wait_finished(&status, Duration::from_secs(5)).await;
    assert_eq!(snap.error.as_deref(), Some("download cancelled"));
    assert_eq!(snap.failure.map(|f| f.kind), Some(DownloadFailureKind::Cancelled));
    assert!(snap.downloaded < snap.total_size);
    wait_removed(&file).await;
    assert!(!file.path().exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-infra download::scenarios -- --ignored"]
async fn cancel_while_checking_the_hash_keeps_the_old_file() {
    // 文件较大，下完后核对 sha256 要一段时间；这期间取消，目标文件不动。
    let data = payload(64 * MIB);
    let server = TestServer::start(data.clone(), ServerConfig::default()).await;
    let file = TempFile::new();
    std::fs::write(file.path(), b"old").unwrap();
    let mut spec = spec(&server, 4, &file);
    spec.sha256 = Some(crate::fs::sha256_hex(&data));
    let manager = manager_with(test_config(), ClientConfig::default());
    let task = manager.create(spec).await.expect("download should start");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let snap = task.status.snapshot().await;
        assert!(!snap.is_finished, "核对完之前就结束了，没测到收尾阶段");
        if snap.total_size > 0 && snap.downloaded == snap.total_size {
            assert_eq!(snap.progress_percentage, 99.0, "没完成不显示 100%");
            break;
        }
        assert!(Instant::now() < deadline, "下载没有完成");
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let snap = manager.cancel(task.id).await.expect("任务还在");
    assert_eq!(snap.failure.map(|f| f.kind), Some(DownloadFailureKind::Cancelled));
    wait_removed(&file).await;
    assert_eq!(std::fs::read(file.path()).unwrap(), b"old", "取消后目标文件不动");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-infra download::scenarios -- --ignored"]
async fn cancel_after_completion_returns_the_completed_task() {
    let data = payload(MIB);
    let server = TestServer::start(data.clone(), ServerConfig::default()).await;
    let file = TempFile::new();
    let manager = manager_with(test_config(), ClientConfig::default());
    let task = manager
        .create(spec(&server, 4, &file))
        .await
        .expect("download should start");
    wait_finished(&task.status, Duration::from_secs(10)).await;
    let snap = manager.cancel(task.id).await.expect("任务还在");
    assert!(snap.error.is_none() && snap.failure.is_none(), "来不及取消，返回完成");
    assert_eq!(snap.progress_percentage, 100.0);
    assert_eq!(std::fs::read(file.path()).unwrap(), data);
}

#[tokio::test]
#[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-infra download::scenarios -- --ignored"]
async fn whole_file_after_a_resume_is_skipped_ahead() {
    // 只有一条连接：中途断开后续传，服务器却对非零起点返回完整文件。
    let server = TestServer::start(
        payload(MIB),
        ServerConfig {
            ignore_range_offsets: true,
            disconnect_first: 1,
            ..Default::default()
        },
    )
    .await;
    download_ok(&server, 1, test_config()).await;
}

#[tokio::test]
#[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-infra download::scenarios -- --ignored"]
async fn unknown_size_download_restarts_after_interruptions() {
    let server = TestServer::start(
        payload(MIB),
        ServerConfig {
            chunked: true,
            disconnect_first: 2,
            ..Default::default()
        },
    )
    .await;
    let file = TempFile::new();
    let status = start_download(&server, 8, test_config(), &file).await;
    let snap = wait_finished(&status, Duration::from_secs(30)).await;
    assert_eq!(snap.error, None, "下载不应失败");
    assert_eq!(snap.total_size, 0, "大小未知");
    assert_eq!(snap.downloaded, server.data.len() as u64, "重下时进度应清零重算");
    assert!(std::fs::read(file.path()).unwrap() == *server.data, "文件内容与源不一致");
    assert!(last_context(&status).is_none(), "不应走分段下载");
    assert_eq!(server.requests(), 3, "两次中断 + 一次完整下载");
    assert!(file.parts().is_empty());
}

#[tokio::test]
#[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-infra download::scenarios -- --ignored"]
async fn empty_file_is_downloaded() {
    let server = TestServer::start(Vec::new(), ServerConfig::default()).await;
    let file = TempFile::new();
    let status = start_download(&server, 8, test_config(), &file).await;
    let snap = wait_finished(&status, Duration::from_secs(10)).await;
    assert_eq!(snap.error, None, "长度为 0 的文件应直接完成");
    assert_eq!(std::fs::read(file.path()).unwrap(), b"");
    assert_eq!(server.requests(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-infra download::scenarios -- --ignored"]
async fn another_version_on_a_new_connection_is_taken_over() {
    // 第一条请求之后的请求都落到版本不同（大小相同）的节点：新连接收到 412，
    // 区间并回第一条连接，由它把这一轮原有的版本读完，不从头重下。
    let other = Arc::new(payload_seeded(2 * MIB, 99));
    let server = TestServer::start(
        payload(2 * MIB),
        ServerConfig {
            switch_to: Some((0, other)),
            chunk_delay: Duration::from_millis(1),
            ..Default::default()
        },
    )
    .await;
    // 第一条连接不能因为机器忙被当成卡住而重连（重连会拿到另一个版本）。
    let mut config = test_config();
    config.stall_timeout = Duration::from_secs(10);
    download_ok(&server, 8, config).await;
    assert_eq!(
        server.stats.precondition_failed.load(Ordering::SeqCst),
        1,
        "收到 412 后不再加连接"
    );
    assert_eq!(server.requests(), 2, "第一条请求 + 一条被拒的新连接，没有从头重下");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-infra download::scenarios -- --ignored"]
async fn changed_file_restarts_when_no_connection_can_take_over() {
    // 第一条连接中途断开，续传时服务器上已经换成另一份（更大的）文件：没有
    // 连接能接着读原来的版本，从头重下新文件；重下按正常规则用多条连接。
    let replacement = Arc::new(payload_seeded(4 * MIB, 99));
    let server = TestServer::start(
        payload(2 * MIB),
        ServerConfig {
            switch_to: Some((0, Arc::clone(&replacement))),
            disconnect_first: 1,
            chunk_delay: Duration::from_millis(1),
            ..Default::default()
        },
    )
    .await;
    let peak = download_ok_with(&server, 8, test_config(), &replacement).await;
    assert!(server.stats.precondition_failed.load(Ordering::SeqCst) > 0, "应收到过 412");
    assert!(peak > 1, "重下时按正常规则可以多连接，峰值 {peak}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-infra download::scenarios -- --ignored"]
async fn changed_last_modified_restarts_even_if_the_server_ignores_conditions() {
    // 服务器只给 Last-Modified、不给 ETag，也不理会 If-Unmodified-Since；第一条
    // 连接中途断开，续传时已经换成另一份同样大小的文件。靠比对响应里的
    // Last-Modified 发现文件变了，从头重下，不能把两个版本拼在一起。
    let replacement = Arc::new(payload_seeded(2 * MIB, 99));
    let original = payload(2 * MIB);
    assert_ne!(
        test_server::last_modified_of(&original),
        test_server::last_modified_of(&replacement)
    );
    let server = TestServer::start(
        original,
        ServerConfig {
            validators: false,
            last_modified: true,
            switch_to: Some((0, Arc::clone(&replacement))),
            disconnect_first: 1,
            chunk_delay: Duration::from_millis(1),
            ..Default::default()
        },
    )
    .await;
    download_ok_with(&server, 8, test_config(), &replacement).await;
}

#[tokio::test]
#[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-infra download::scenarios -- --ignored"]
async fn changed_content_found_while_skipping_ahead_restarts() {
    // 服务器不给 ETag，任务带哈希；续传时服务器忽略范围返回了另一份内容，
    // 跳过开头时逐字节比对发现不一致，从头重下。
    let replacement = payload_seeded(MIB, 99);
    let server = TestServer::start(
        payload(MIB),
        ServerConfig {
            validators: false,
            ignore_range_offsets: true,
            disconnect_first: 1,
            switch_to: Some((0, Arc::new(replacement.clone()))),
            ..Default::default()
        },
    )
    .await;
    let file = TempFile::new();
    let mut spec = spec(&server, 1, &file);
    spec.sha256 = Some(crate::fs::sha256_hex(&replacement));
    let status = start_spec(manager_with(test_config(), ClientConfig::default()), spec).await;
    assert_downloaded(&status, &file, 1, &replacement).await;
}

#[tokio::test]
#[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-infra download::scenarios -- --ignored"]
async fn file_that_keeps_changing_fails_after_the_restart_limit() {
    // 每次请求落到版本不同的节点：每轮续传都收到 412，首轮加重下 2 次后报告文件已变化。
    let server = TestServer::start(
        payload(MIB),
        ServerConfig {
            alternate: Some(Arc::new(payload_seeded(MIB, 99))),
            cut_full_responses: true,
            ..Default::default()
        },
    )
    .await;
    let (error, failure) = download_err(&server, 1, test_config()).await;
    assert!(error.contains("changed"), "{error}");
    assert_eq!(failure.kind, DownloadFailureKind::FileChanged);
    assert_eq!(server.requests(), 6, "3 轮，每轮第一条请求 + 一次续传");
}

#[tokio::test]
#[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-infra download::scenarios -- --ignored"]
async fn slow_transfer_outlives_the_client_total_timeout() {
    // 客户端整体超时 1 秒，下载要 2 秒多；不支持 Range，被切断就只能从头重来。
    let server = TestServer::start(
        payload(256 * KIB),
        ServerConfig {
            supports_range: false,
            chunk_delay: Duration::from_millis(150),
            ..Default::default()
        },
    )
    .await;
    let client_config = ClientConfig {
        timeout: TimeoutPolicy {
            connect: Duration::from_secs(1),
            read: Duration::from_secs(5),
            total: Duration::from_secs(1),
        },
        ..ClientConfig::default()
    };
    let file = TempFile::new();
    let status =
        start_spec(manager_with(test_config(), client_config), spec(&server, 1, &file)).await;
    let snap = wait_finished(&status, Duration::from_secs(30)).await;
    assert_eq!(snap.error, None, "慢速下载不应被整体超时切断");
    assert_eq!(server.requests(), 1, "一次完整下载，没有被切断重来");
    assert!(std::fs::read(file.path()).unwrap() == *server.data);
}

#[tokio::test]
#[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-infra download::scenarios -- --ignored"]
async fn failed_download_leaves_the_existing_file_alone() {
    // 目标路径上已有旧文件：下载期间只写临时文件，失败后旧文件原样保留。
    let server = TestServer::start(
        payload(512 * KIB),
        ServerConfig {
            disconnect_first: 1,
            ..Default::default()
        },
    )
    .await;
    let file = TempFile::new();
    std::fs::write(file.path(), b"previous version").unwrap();
    let mut config = test_config();
    config.max_attempts = 0;
    let status = start_download(&server, 1, config, &file).await;
    let snap = wait_finished(&status, Duration::from_secs(30)).await;
    assert!(snap.error.is_some(), "第一次断开就应失败");
    wait_removed(&file).await;
    assert_eq!(std::fs::read(file.path()).unwrap(), b"previous version");
}

#[tokio::test]
#[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-infra download::scenarios -- --ignored"]
async fn existing_part_files_are_left_alone() {
    // 目录里原本就有一个同名的 `.part` 文件（别人的）：不能被打开、清空或删除。
    let server = TestServer::start(payload(512 * KIB), ServerConfig::default()).await;
    let file = TempFile::new();
    let foreign = PathBuf::from(format!("{}.part", file.path().display()));
    std::fs::write(&foreign, b"not ours").unwrap();
    let status = start_download(&server, 4, test_config(), &file).await;
    wait_finished(&status, Duration::from_secs(10)).await;
    assert_eq!(std::fs::read(&foreign).unwrap(), b"not ours");
    assert!(std::fs::read(file.path()).unwrap() == *server.data);
}

#[tokio::test]
#[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-infra download::scenarios -- --ignored"]
async fn hash_mismatch_fails_and_keeps_nothing() {
    let server = TestServer::start(payload(512 * KIB), ServerConfig::default()).await;
    let file = TempFile::new();
    let mut spec = spec(&server, 4, &file);
    spec.sha256 = Some(crate::fs::sha256_hex(b"something else"));
    let status = start_spec(manager_with(test_config(), ClientConfig::default()), spec).await;
    let snap = wait_finished(&status, Duration::from_secs(10)).await;
    assert_eq!(snap.failure.map(|f| f.kind), Some(DownloadFailureKind::ChecksumMismatch));
    wait_removed(&file).await;
    assert!(!file.path().exists(), "校验不过不应出现目标文件");
}

#[tokio::test]
#[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-infra download::scenarios -- --ignored"]
async fn matching_file_on_disk_is_not_downloaded_again() {
    let server = TestServer::start(payload(512 * KIB), ServerConfig::default()).await;
    let file = TempFile::new();
    std::fs::write(file.path(), &*server.data).unwrap();
    let mut spec = spec(&server, 4, &file);
    spec.on_conflict = DownloadConflictPolicy::Ask;
    spec.sha256 = Some(crate::fs::sha256_hex(&*server.data));
    let status = start_spec(manager_with(test_config(), ClientConfig::default()), spec).await;
    let snap = status.snapshot().await;
    assert!(snap.is_finished && snap.error.is_none(), "哈希一致直接完成，不看冲突参数");
    assert_eq!(server.requests(), 0, "不应发出任何请求");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-infra download::scenarios -- --ignored"]
async fn replacing_a_running_task_waits_for_its_cleanup() {
    let server = TestServer::start(
        payload(4 * MIB),
        ServerConfig {
            chunk_delay: Duration::from_millis(2),
            ..Default::default()
        },
    )
    .await;
    let file = TempFile::new();
    let manager = manager_with(test_config(), ClientConfig::default());
    let first = manager.create(spec(&server, 4, &file)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;

    let mut replace = spec(&server, 4, &file);
    replace.on_conflict = DownloadConflictPolicy::Replace;
    let second = manager.create(replace).await.unwrap();
    assert!(first.status.cancelled(), "替换取消了前一个任务");
    // 连续取消再创建：前一个等待中的任务被撤掉，只留最后一个。
    let mut again = spec(&server, 4, &file);
    again.on_conflict = DownloadConflictPolicy::Replace;
    let third = manager.create(again).await.unwrap();
    assert!(second.status.cancelled());

    assert_downloaded(&third.status, &file, 4, &server.data).await;
    assert_eq!(manager.limiter().in_use(), 0, "连接名额都已归还");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-infra download::scenarios -- --ignored"]
async fn per_server_limit_is_shared_across_tasks() {
    let server = TestServer::start(
        payload(4 * MIB),
        ServerConfig {
            chunk_delay: Duration::from_millis(1),
            ..Default::default()
        },
    )
    .await;
    let manager = manager_with(test_config(), ClientConfig::default());
    manager.limiter().set_limits(DownloadConnectionLimits {
        total: 64,
        per_task: 3,
        per_server: 3,
    });
    let files = [TempFile::new(), TempFile::new()];
    let mut tasks = Vec::new();
    for file in &files {
        tasks.push(manager.create(spec(&server, 3, file)).await.unwrap());
    }
    for (task, file) in tasks.iter().zip(&files) {
        assert_downloaded(&task.status, file, 3, &server.data).await;
    }
    // 服务器端发现连接断开有延迟，按客户端占用的名额计。
    let peak = manager.limiter().peak();
    assert!(peak <= 3, "同一服务器同时最多 3 条连接，实际 {peak}");
    assert_eq!(manager.limiter().in_use(), 0);
}

/// 可以随时换掉的客户端（模拟改代理）：每换一次，世代加一。
struct SwitchableClient {
    current: std::sync::Mutex<NetClient>,
    revision: std::sync::atomic::AtomicU64,
}

impl SwitchableClient {
    fn new(client_config: &ClientConfig) -> Arc<Self> {
        Arc::new(Self {
            current: std::sync::Mutex::new(
                NetClient::from_config(client_config)
                    .unwrap()
                    .with_revision(1),
            ),
            revision: std::sync::atomic::AtomicU64::new(1),
        })
    }

    /// 换成按 `client_config` 建的新客户端。
    fn switch(&self, client_config: &ClientConfig) {
        let revision = self.revision.fetch_add(1, Ordering::SeqCst) + 1;
        *self.current.lock().unwrap() = NetClient::from_config(client_config)
            .unwrap()
            .with_revision(revision);
    }

    fn manager(self: &Arc<Self>, config: SegmentConfig) -> DownloadManager {
        let clients = Arc::clone(self);
        DownloadManager::with_config(
            Box::new(move || Ok(clients.current.lock().unwrap().clone())),
            config,
        )
    }
}

/// 走一个连不上的代理的客户端（本机 1 号端口没有服务）。
fn dead_proxy() -> ClientConfig {
    ClientConfig {
        proxy: Some("http://127.0.0.1:1".into()),
        ..ClientConfig::default()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-infra download::scenarios -- --ignored"]
async fn queued_task_uses_the_client_current_when_it_starts() {
    // 第一个任务占着唯一的连接名额；第二个任务排队期间代理先改成连不上的、
    // 又改回能用的。第二个任务开始时用的是当时的客户端，能下完。
    let server = TestServer::start(
        payload(MIB),
        ServerConfig {
            chunk_delay: Duration::from_millis(2),
            ..Default::default()
        },
    )
    .await;
    let clients = SwitchableClient::new(&ClientConfig::default());
    let manager = clients.manager(test_config());
    manager
        .limiter()
        .set_limits(DownloadConnectionLimits { total: 1, per_task: 1, per_server: 1 });
    let first_file = TempFile::new();
    let first = manager.create(spec(&server, 1, &first_file)).await.unwrap();
    clients.switch(&dead_proxy());
    let second_file = TempFile::new();
    let second = manager
        .create(spec(&server, 1, &second_file))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!second.status.snapshot().await.started, "第二个任务应还在排队");
    clients.switch(&ClientConfig::default());
    assert_downloaded(&first.status, &first_file, 1, &server.data).await;
    assert_downloaded(&second.status, &second_file, 1, &server.data).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-infra download::scenarios -- --ignored"]
async fn failure_on_an_outdated_client_gets_one_free_retry() {
    // 不允许重试（max_attempts = 0）。第一个响应传到一半断开：
    // - 断开前改了代理：这次失败用的是旧客户端，不计数，马上用新客户端重试，能下完；
    // - 没改代理：按平常的规则，失败一次就判定失败。
    let config = SegmentConfig { max_attempts: 0, ..test_config() };
    for proxy_changed in [true, false] {
        let server = TestServer::start(
            payload(MIB),
            ServerConfig {
                disconnect_first: 1,
                chunk_delay: Duration::from_millis(2),
                ..Default::default()
            },
        )
        .await;
        let clients = SwitchableClient::new(&ClientConfig::default());
        let manager = clients.manager(config.clone());
        let file = TempFile::new();
        let task = manager.create(spec(&server, 1, &file)).await.unwrap();
        if proxy_changed {
            clients.switch(&ClientConfig::default());
        }
        let snap = wait_finished(&task.status, Duration::from_secs(30)).await;
        if proxy_changed {
            assert_eq!(snap.error, None, "旧客户端上的失败应换新客户端再试一次");
            assert_eq!(std::fs::read(file.path()).unwrap(), server.data.as_slice());
        } else {
            assert!(snap.error.is_some(), "没改代理时失败一次就应判定失败");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "起本地 HTTP 服务器；手动运行：cargo test -p sealantern-infra download::scenarios -- --ignored"]
async fn retries_after_a_proxy_change_use_the_new_client() {
    // 下载中途改成一个连不上的代理，然后第一个响应断开：续传用的是新的
    // （连不上的）客户端，所以任务最终失败。若续传还用旧客户端，会下完。
    let server = TestServer::start(
        payload(MIB),
        ServerConfig {
            disconnect_first: 1,
            chunk_delay: Duration::from_millis(2),
            ..Default::default()
        },
    )
    .await;
    let clients = SwitchableClient::new(&ClientConfig::default());
    let manager = clients.manager(SegmentConfig { max_attempts: 1, ..test_config() });
    let file = TempFile::new();
    let task = manager.create(spec(&server, 1, &file)).await.unwrap();
    clients.switch(&dead_proxy());
    let snap = wait_finished(&task.status, Duration::from_secs(30)).await;
    let failure = snap.failure.expect("续传走连不上的新代理，应失败");
    assert_eq!(failure.kind, DownloadFailureKind::Network);
    assert_eq!(server.requests(), 1, "之后的请求都发给了新代理，没到服务器");
}
