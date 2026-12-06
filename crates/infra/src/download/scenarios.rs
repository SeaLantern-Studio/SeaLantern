//! 分段下载的端到端场景测试：对着本地测试服务器下载，校验文件内容和最终状态。

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crate::download::chunk::{DownloadContext, SegmentConfig};
use crate::download::failure::{DownloadFailure, DownloadFailureKind};
use crate::download::multi::Downloader;
use crate::download::status::{DownloadSnapshot, DownloadStatus};
use crate::download::test_server::{ServerConfig, TestServer};
use crate::net::{ClientConfig, NetClient};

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
    let mut state = 0x1234_5678_u32;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state >> 24) as u8
        })
        .collect()
}

struct TempFile(std::path::PathBuf);

impl TempFile {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("sl-download-test-{}.bin", uuid::Uuid::new_v4())))
    }

    fn path(&self) -> &str {
        self.0.to_str().unwrap()
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// 启动下载，返回状态句柄和本次下载的上下文（无 Content-Length 时没有上下文）。
async fn start_download(
    server: &TestServer,
    threads: usize,
    config: SegmentConfig,
    file: &TempFile,
) -> (Arc<DownloadStatus>, Option<Arc<DownloadContext>>) {
    let client = NetClient::from_config(&ClientConfig::default()).unwrap();
    let downloader = Downloader::with_config(Box::new(move || Ok(client.clone())), config);
    let status = downloader
        .download(&server.url, file.path(), threads)
        .await
        .expect("download should start");
    let ctx = downloader.last_context.lock().unwrap().take();
    (status, ctx)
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

/// 下载完成并校验：没有错误、进度恰好等于总大小、内容一致、连接数不超过上限。
///
/// 返回客户端同时存活连接数的峰值。
async fn download_ok(server: &TestServer, threads: usize, config: SegmentConfig) -> usize {
    let file = TempFile::new();
    let (status, ctx) = start_download(server, threads, config, &file).await;
    let snap = wait_finished(&status, Duration::from_secs(30)).await;
    assert_eq!(snap.error, None, "下载不应失败");
    assert_eq!(snap.downloaded, snap.total_size, "进度应恰好等于总大小");
    assert_segments_cover_file(&snap);
    let written = std::fs::read(&file.0).unwrap();
    assert!(written == *server.data, "文件内容与源不一致");
    let peak = ctx
        .expect("应走分段下载")
        .peak_connections
        .load(Ordering::SeqCst);
    assert!(peak <= threads, "客户端同时连接数 {peak} 超过上限 {threads}");
    peak
}

/// 下载失败，返回诊断文本和结构化原因。
async fn download_err(
    server: &TestServer,
    threads: usize,
    config: SegmentConfig,
) -> (String, DownloadFailure) {
    let file = TempFile::new();
    let (status, _) = start_download(server, threads, config, &file).await;
    let snap = wait_finished(&status, Duration::from_secs(30)).await;
    (snap.error.expect("下载应失败"), snap.failure.expect("失败应带结构化原因"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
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
    let (status, _) = start_download(&server, 8, test_config(), &file).await;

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
async fn small_file_uses_a_single_connection() {
    let server = TestServer::start(payload(100 * KIB), ServerConfig::default()).await;
    let peak = download_ok(&server, 8, test_config()).await;
    assert_eq!(peak, 1);
    assert_eq!(server.requests(), 2, "探测 + 一条连接");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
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
async fn throttled_first_connection_is_retried() {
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
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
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
async fn stalled_connections_are_abandoned_and_resumed() {
    let server = TestServer::start(
        payload(2 * MIB),
        ServerConfig {
            stall_rate: 0.3,
            seed: 11,
            ..Default::default()
        },
    )
    .await;
    download_ok(&server, 4, test_config()).await;
    assert!(server.stats.faults.load(Ordering::SeqCst) > 0, "应注入过卡住");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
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

#[tokio::test]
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
    // download_ok 同时校验了进度没有因重下而重复累计。
    download_ok(&server, 8, test_config()).await;
}

#[tokio::test]
async fn permanent_error_fails_without_retrying() {
    let server = TestServer::start(
        payload(512 * KIB),
        ServerConfig {
            status_after_probe: Some(404),
            ..Default::default()
        },
    )
    .await;
    let (error, failure) = download_err(&server, 8, test_config()).await;
    assert!(error.contains("404"), "错误信息应包含真实状态码: {error}");
    assert_eq!(failure, DownloadFailure::from_http_status(404));
    assert_eq!(server.requests(), 2, "404 不应重试");
}

#[tokio::test]
async fn probe_failure_becomes_a_failed_task() {
    // 探测阶段就失败时也返回任务，宿主从同一处拿到结构化原因。
    let server = TestServer::start(
        payload(KIB),
        ServerConfig {
            status_always: Some(404),
            ..Default::default()
        },
    )
    .await;
    let (error, failure) = download_err(&server, 8, test_config()).await;
    assert!(error.contains("404"), "{error}");
    assert_eq!(failure.kind, DownloadFailureKind::NotFound);
    assert_eq!(failure.http_status, Some(404));
}

#[tokio::test]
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
async fn cancel_stops_the_download() {
    let server = TestServer::start(
        payload(4 * MIB),
        ServerConfig {
            chunk_delay: Duration::from_millis(5),
            ..Default::default()
        },
    )
    .await;
    let file = TempFile::new();
    let (status, _) = start_download(&server, 4, test_config(), &file).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    status.cancel();
    let snap = wait_finished(&status, Duration::from_secs(5)).await;
    assert_eq!(snap.error.as_deref(), Some("下载已取消"));
    assert_eq!(snap.failure.map(|f| f.kind), Some(DownloadFailureKind::Cancelled));
    assert!(snap.downloaded < snap.total_size);
}
