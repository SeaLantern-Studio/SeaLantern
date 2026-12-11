//! 单条连接的下载。
//!
//! 连接从所属段的当前位置请求到文件末尾（开放区间），收到的数据先向
//! `SegmentPlan` 认领再写入文件；段的终点被调度器缩短后，写到终点就主动
//! 断开。连接只负责传输和报告结果，是否重试、并发多少由调度器决定。

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use reqwest::StatusCode;
use reqwest::header::{CONTENT_RANGE, RANGE, RETRY_AFTER};
use tokio::fs::OpenOptions;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufWriter, SeekFrom};
use tokio::sync::mpsc::UnboundedSender;

use crate::download::failure::{DownloadFailure, DownloadFailureKind};
use crate::download::segments::{SegmentId, SegmentPlan};
use crate::download::status::DownloadStatus;
use crate::net::client::NetClient;
use crate::observability;

/// 累计多少字节后再更新一次共享进度，减少原子操作。
const PROGRESS_FLUSH_BYTES: u64 = 256 * 1024;

/// `Retry-After` 最多等待多久，避免服务器给出过长的等待时间。
const MAX_RETRY_AFTER: Duration = Duration::from_secs(60);

/// 下载请求的整体超时，覆盖客户端默认的 120 秒。
///
/// 客户端的整体超时从发出请求一直算到响应体读完，大文件或慢速镜像一条
/// 连接往往要读几分钟，会被中途切断（不支持 Range 时只能从头重下，永远
/// 下不完）。卡住由 `stall_timeout` 和客户端的读超时判断，这里只防止
/// 请求无限期挂着。
const DOWNLOAD_REQUEST_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);

/// 分段下载的调度参数。
#[derive(Debug, Clone)]
pub(crate) struct SegmentConfig {
    /// 切分后每段的最小字节数；剩余不足两倍时不再切分。
    pub min_segment_size: u64,
    /// 同一区间连续失败（且没有任何进展）多少次后放弃整个任务。
    pub max_attempts: u32,
    /// 重试退避的基础延迟，每次失败翻倍。
    pub retry_base_delay: Duration,
    /// 重试退避的上限。
    pub retry_max_delay: Duration,
    /// 新连接被拒绝后暂停增加连接的基础时长，每次被拒翻倍。
    pub growth_cooldown: Duration,
    /// 暂停增加连接的上限。
    pub max_growth_cooldown: Duration,
    /// 新连接被拒绝几次后，不再尝试提高并发上限。
    pub max_growth_probes: u32,
    /// 连接多久没有收到数据就视为卡住。
    pub stall_timeout: Duration,
}

impl Default for SegmentConfig {
    fn default() -> Self {
        Self {
            min_segment_size: 1024 * 1024,
            max_attempts: 8,
            retry_base_delay: Duration::from_millis(500),
            retry_max_delay: Duration::from_secs(15),
            growth_cooldown: Duration::from_secs(2),
            max_growth_cooldown: Duration::from_secs(30),
            max_growth_probes: 3,
            stall_timeout: Duration::from_secs(30),
        }
    }
}

/// 一次下载任务内所有连接共享的上下文。
pub(crate) struct DownloadContext {
    pub client: NetClient,
    pub url: String,
    /// 写入的文件；经 `Downloader` 启动时是 `<目标>.part`。
    pub path: String,
    pub total_size: u64,
    pub status: Arc<DownloadStatus>,
    pub(super) plan: Arc<Mutex<SegmentPlan>>,
    pub config: SegmentConfig,
    /// 当前存活的连接数（从发起请求到断开）。
    pub live_connections: AtomicUsize,
    /// 同时存活连接数的峰值。
    pub peak_connections: AtomicUsize,
    /// 连接是否接受服务器忽略 Range 返回的完整文件（跳过起点之前的字节）。
    ///
    /// 服务器对非零起点返回了完整文件、而且没有其他连接能接手这一段时，
    /// 由调度器打开；之前新连接遇到这种情况只是被拒绝，区间并回前一段。
    pub accept_full_response: AtomicBool,
}

impl DownloadContext {
    pub fn new(
        client: NetClient,
        url: &str,
        path: &str,
        total_size: u64,
        status: Arc<DownloadStatus>,
        config: SegmentConfig,
    ) -> Self {
        let plan = Arc::new(Mutex::new(SegmentPlan::new(total_size)));
        status.attach_plan(Arc::clone(&plan));
        Self {
            client,
            url: url.to_string(),
            path: path.to_string(),
            total_size,
            status,
            plan,
            config,
            live_connections: AtomicUsize::new(0),
            peak_connections: AtomicUsize::new(0),
            accept_full_response: AtomicBool::new(false),
        }
    }

    pub(super) fn plan(&self) -> std::sync::MutexGuard<'_, SegmentPlan> {
        // 持锁期间只做纯计算，不会 panic；即便中毒，计划状态也仍然可用。
        self.plan
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// 连接向调度器报告的事件。
#[derive(Debug)]
pub(super) enum WorkerEvent {
    /// 服务器已按预期响应，开始传输。
    Connected,
    /// 段已写完。
    Finished,
    /// 连接失败退出。
    Failed {
        id: SegmentId,
        failure: Failure,
        /// 失败前是否已经开始传输。
        connected: bool,
        /// 失败前是否写入过数据。
        progressed: bool,
    },
}

/// 连接失败的原因。
#[derive(Debug)]
pub(super) enum Failure {
    /// 服务器限流或暂时不可用（429 / 503），可能带有 `Retry-After`。
    Throttled {
        status: u16,
        retry_after: Option<Duration>,
    },
    /// 服务器返回了其他错误状态码。
    Http(u16),
    /// 服务器没有按 Range 返回所请求的区间。
    RangeIgnored { status: u16 },
    /// 网络错误：无法连接、连接中断、请求超时等。
    Network(String),
    /// 连接在一段时间内没有收到任何数据。
    Stalled(Duration),
    /// 响应在段写完之前就结束了。
    EarlyEof,
    /// 本地文件读写失败。
    Io(std::io::Error),
    /// 服务器上的文件和开始下载时不是同一份（大小或内容对不上）。
    Changed(String),
}

impl Failure {
    /// 服务器要求的等待时间。
    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Failure::Throttled { retry_after, .. } => *retry_after,
            _ => None,
        }
    }

    /// 归类为面向宿主的失败原因。
    pub fn to_failure(&self) -> DownloadFailure {
        match self {
            Failure::Throttled { status, .. } | Failure::Http(status) => {
                DownloadFailure::from_http_status(*status)
            }
            Failure::RangeIgnored { status } => DownloadFailure {
                kind: DownloadFailureKind::RangeUnsupported,
                http_status: Some(*status),
            },
            Failure::Network(_) | Failure::Stalled(_) | Failure::EarlyEof => {
                DownloadFailure::new(DownloadFailureKind::Network)
            }
            Failure::Io(_) => DownloadFailure::new(DownloadFailureKind::FileWrite),
            Failure::Changed(_) => DownloadFailure::new(DownloadFailureKind::FileChanged),
        }
    }

    /// 服务器忽略 Range、返回了完整文件（而不是起点不对的 206）。
    pub fn is_full_response(&self) -> bool {
        matches!(self, Failure::RangeIgnored { status } if *status != 206)
    }

    /// 重试也无法恢复的错误（文件不存在、无权访问等）。
    pub fn is_permanent(&self) -> bool {
        match self {
            Failure::Http(status) => (400..500).contains(status) && !matches!(status, 408 | 425),
            Failure::Io(_) => true,
            _ => false,
        }
    }
}

/// 英文诊断文本，写入日志和 `DownloadSnapshot.error`。
///
/// infra 不决定用户语言：这里只负责准确描述原因（含真实状态码），
/// 面向用户的文案由宿主按 locale 处理。
impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failure::Throttled { status: 429, .. } => {
                write!(f, "rate limited by server (HTTP 429)")
            }
            Failure::Throttled { status, .. } => {
                write!(f, "server temporarily unavailable (HTTP {status})")
            }
            Failure::Http(404) => write!(f, "file not found on server (HTTP 404)"),
            Failure::Http(status @ (401 | 403)) => {
                write!(f, "access denied by server (HTTP {status})")
            }
            Failure::Http(status) => write!(f, "server returned an error (HTTP {status})"),
            Failure::RangeIgnored { status } => {
                write!(f, "server did not honor the Range request (HTTP {status})")
            }
            Failure::Network(detail) => write!(f, "network error: {detail}"),
            Failure::Stalled(timeout) => {
                write!(f, "no data received for {}s", timeout.as_secs().max(1))
            }
            Failure::EarlyEof => write!(f, "connection closed before the transfer completed"),
            Failure::Io(err) => write!(f, "failed to write file: {err}"),
            Failure::Changed(detail) => write!(f, "file on server changed: {detail}"),
        }
    }
}

/// 运行一条连接，结束后向调度器报告结果。
pub(super) async fn run_segment(
    ctx: Arc<DownloadContext>,
    id: SegmentId,
    start: u64,
    events: UnboundedSender<WorkerEvent>,
) {
    let live = ctx.live_connections.fetch_add(1, Ordering::SeqCst) + 1;
    ctx.peak_connections.fetch_max(live, Ordering::SeqCst);
    let mut connected = false;
    let mut progressed = false;
    // transfer 返回时响应已被丢弃，连接随之断开。
    let result = transfer(&ctx, id, start, &events, &mut connected, &mut progressed).await;
    ctx.live_connections.fetch_sub(1, Ordering::SeqCst);
    let event = match result {
        Ok(()) => {
            observability::chunk_completed(&ctx.url, start, ctx.total_size - 1);
            WorkerEvent::Finished
        }
        Err(failure) => WorkerEvent::Failed { id, failure, connected, progressed },
    };
    // 调度器已退出（任务结束或取消）时发送失败，忽略即可。
    let _ = events.send(event);
}

async fn transfer(
    ctx: &DownloadContext,
    id: SegmentId,
    start: u64,
    events: &UnboundedSender<WorkerEvent>,
    connected: &mut bool,
    progressed: &mut bool,
) -> Result<(), Failure> {
    observability::chunk_started(&ctx.url, start, ctx.total_size - 1);
    let stall = ctx.config.stall_timeout;

    let request = ctx
        .client
        .get_reqwest_client()
        .get(&ctx.url)
        .header(RANGE, format!("bytes={}-{}", start, ctx.total_size - 1))
        .timeout(DOWNLOAD_REQUEST_TIMEOUT)
        .send();
    let mut response = tokio::time::timeout(stall, request)
        .await
        .map_err(|_| Failure::Stalled(stall))?
        .map_err(|err| Failure::Network(describe_reqwest_error(&err)))?;

    let mut skip = check_response(
        &response,
        start,
        ctx.total_size,
        ctx.accept_full_response.load(Ordering::Relaxed),
    )?;
    // 要跳过的开头里已经落盘的部分，逐字节核对，确认是同一份文件。
    let verify = if skip > 0 {
        ctx.plan().flushed_ranges()
    } else {
        Vec::new()
    };
    let mut reader = None;
    ctx.plan().mark_connected(id);
    *connected = true;
    let _ = events.send(WorkerEvent::Connected);

    let file = OpenOptions::new()
        .write(true)
        .open(&ctx.path)
        .await
        .map_err(Failure::Io)?;
    let mut writer = BufWriter::with_capacity(128 * 1024, file);
    writer
        .seek(SeekFrom::Start(start))
        .await
        .map_err(Failure::Io)?;

    let mut unreported = 0u64;
    let mut written = start;
    let streamed = async {
        loop {
            let chunk = match tokio::time::timeout(stall, response.chunk()).await {
                Err(_) => return Err(Failure::Stalled(stall)),
                Ok(Err(err)) => return Err(Failure::Network(describe_reqwest_error(&err))),
                Ok(Ok(None)) => return Err(Failure::EarlyEof),
                Ok(Ok(Some(chunk))) => chunk,
            };

            // 完整文件的响应：先丢掉起点之前的字节（丢之前核对已落盘的部分）。
            let skipped = skip.min(chunk.len() as u64);
            if skipped > 0 {
                let offset = start - skip;
                verify_skipped(&mut reader, &ctx.path, &verify, offset, &chunk[..skipped as usize])
                    .await?;
            }
            skip -= skipped;
            let data = &chunk[skipped as usize..];
            if data.is_empty() {
                continue;
            }

            let claim = ctx.plan().claim(id, data.len() as u64);
            if claim.allowed > 0 {
                writer
                    .write_all(&data[..claim.allowed as usize])
                    .await
                    .map_err(Failure::Io)?;
                *progressed = true;
                written += claim.allowed;
                unreported += claim.allowed;
                if unreported >= PROGRESS_FLUSH_BYTES {
                    add_progress(&ctx.status, unreported);
                    unreported = 0;
                }
            }
            if claim.finished {
                // 段已写完（或被切短）：主动断开，剩余数据交给其他连接。
                return Ok(());
            }
        }
    }
    .await;

    // 无论成败都先落盘再报告，调度器据此重新分配的区间才不会和未写入的数据重叠。
    let flushed = writer.flush().await;
    add_progress(&ctx.status, unreported);
    match (streamed, flushed) {
        (_, Err(err)) => Err(Failure::Io(err)),
        (result, Ok(())) => {
            ctx.plan().mark_flushed(id, written);
            result
        }
    }
}

/// 核对完整文件响应里要跳过的字节：和已落盘的部分（`flushed`）逐字节比较。
///
/// `offset` 是 `data` 在文件中的位置。对不上说明服务器上已经不是同一份文件。
async fn verify_skipped(
    reader: &mut Option<tokio::fs::File>,
    path: &str,
    flushed: &[(u64, u64)],
    offset: u64,
    data: &[u8],
) -> Result<(), Failure> {
    let end = offset + data.len() as u64;
    for &(from, to) in flushed {
        let (lo, hi) = (from.max(offset), to.min(end));
        if lo >= hi {
            continue;
        }
        if reader.is_none() {
            *reader = Some(tokio::fs::File::open(path).await.map_err(Failure::Io)?);
        }
        let file = reader.as_mut().expect("reader opened above");
        let mut on_disk = vec![0u8; (hi - lo) as usize];
        file.seek(SeekFrom::Start(lo)).await.map_err(Failure::Io)?;
        file.read_exact(&mut on_disk).await.map_err(Failure::Io)?;
        let received = &data[(lo - offset) as usize..(hi - offset) as usize];
        if let Some(i) = on_disk.iter().zip(received).position(|(a, b)| a != b) {
            return Err(Failure::Changed(format!(
                "content at byte {} differs from what was already downloaded",
                lo + i as u64
            )));
        }
    }
    Ok(())
}

/// 文件大小未知时整份下载一次：从头请求，写到响应结束为止。
///
/// 没有总大小就无法分段，也无法续传；失败后由调度器决定是否从头重来。
/// `progressed` 表示这次写入过数据。
pub(super) async fn stream_whole(
    ctx: &StreamContext,
    progressed: &mut bool,
) -> Result<(), Failure> {
    let stall = ctx.config.stall_timeout;
    let request = ctx
        .client
        .get_reqwest_client()
        .get(&ctx.url)
        .timeout(DOWNLOAD_REQUEST_TIMEOUT)
        .send();
    let mut response = tokio::time::timeout(stall, request)
        .await
        .map_err(|_| Failure::Stalled(stall))?
        .map_err(|err| Failure::Network(describe_reqwest_error(&err)))?;
    check_response(&response, 0, 0, false)?;

    if let Some(parent) = std::path::Path::new(&ctx.path).parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(Failure::Io)?;
    }
    let file = tokio::fs::File::create(&ctx.path)
        .await
        .map_err(Failure::Io)?;
    let mut writer = BufWriter::with_capacity(128 * 1024, file);

    let mut unreported = 0u64;
    let streamed = async {
        loop {
            let chunk = match tokio::time::timeout(stall, response.chunk()).await {
                Err(_) => return Err(Failure::Stalled(stall)),
                Ok(Err(err)) => return Err(Failure::Network(describe_reqwest_error(&err))),
                Ok(Ok(None)) => return Ok(()),
                Ok(Ok(Some(chunk))) => chunk,
            };
            writer.write_all(&chunk).await.map_err(Failure::Io)?;
            *progressed = true;
            unreported += chunk.len() as u64;
            if unreported >= PROGRESS_FLUSH_BYTES {
                add_progress(&ctx.status, unreported);
                unreported = 0;
            }
        }
    }
    .await;

    let flushed = writer.flush().await;
    add_progress(&ctx.status, unreported);
    match (streamed, flushed) {
        (_, Err(err)) => Err(Failure::Io(err)),
        (result, Ok(())) => result,
    }
}

/// 文件大小未知时，单连接整份下载共享的上下文。
pub(crate) struct StreamContext {
    pub client: NetClient,
    pub url: String,
    /// 写入的文件；经 `Downloader` 启动时是 `<目标>.part`。
    pub path: String,
    pub status: Arc<DownloadStatus>,
    pub config: SegmentConfig,
}

fn add_progress(status: &DownloadStatus, bytes: u64) {
    if bytes > 0 {
        status.downloaded.fetch_add(bytes, Ordering::Relaxed);
    }
}

/// 检查服务器是否返回了从 `start` 开始的数据，返回需要先跳过的字节数。
///
/// - `total_size`：开始下载时的文件大小，0 表示未知（不核对）
/// - `accept_full_response`：服务器忽略 Range 返回完整文件时，是否跳过起点
///   之前的字节继续使用（否则视为 `RangeIgnored`）
fn check_response(
    response: &reqwest::Response,
    start: u64,
    total_size: u64,
    accept_full_response: bool,
) -> Result<u64, Failure> {
    let status = response.status();
    if status.is_success() {
        let content_range = response
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|value| value.to_str().ok());
        return check_body(
            status.as_u16(),
            content_range,
            response.content_length(),
            start,
            total_size,
            accept_full_response,
        );
    }
    if status == StatusCode::TOO_MANY_REQUESTS || status == StatusCode::SERVICE_UNAVAILABLE {
        return Err(Failure::Throttled {
            status: status.as_u16(),
            retry_after: retry_after(response),
        });
    }
    Err(Failure::Http(status.as_u16()))
}

/// 检查成功响应的内容是否可用，参数见 `check_response`。
///
/// 响应里的文件大小（206 的 `Content-Range` 总大小、200 的 `Content-Length`）
/// 和开始时不同，说明服务器上已经换了文件（比如镜像站的不同节点版本不同），
/// 和已下载的部分拼在一起会得到坏文件。
fn check_body(
    status: u16,
    content_range: Option<&str>,
    content_length: Option<u64>,
    start: u64,
    total_size: u64,
    accept_full_response: bool,
) -> Result<u64, Failure> {
    let changed = |reported: u64| {
        Failure::Changed(format!("server now reports {reported} bytes, expected {total_size}"))
    };
    if status == StatusCode::PARTIAL_CONTENT.as_u16() {
        let Some((actual, total)) = content_range.and_then(parse_content_range) else {
            return Err(Failure::RangeIgnored { status });
        };
        if let Some(total) = total
            && total_size > 0
            && total != total_size
        {
            return Err(changed(total));
        }
        return if actual == start {
            Ok(0)
        } else {
            Err(Failure::RangeIgnored { status })
        };
    }
    // 其他 2xx 返回的是完整文件。
    if let Some(length) = content_length
        && total_size > 0
        && length != total_size
    {
        return Err(changed(length));
    }
    // 从头下载时直接使用，否则要先跳过起点之前的部分。
    if start == 0 || accept_full_response {
        Ok(start)
    } else {
        Err(Failure::RangeIgnored { status })
    }
}

/// 解析 `Content-Range: bytes <start>-<end>/<total>`，返回起点和总大小（`*` 为未知）。
fn parse_content_range(value: &str) -> Option<(u64, Option<u64>)> {
    let range = value.trim().strip_prefix("bytes")?.trim_start();
    let (span, total) = range.split_once('/')?;
    let start = span.split('-').next()?.trim().parse().ok()?;
    let total = match total.trim() {
        "*" => None,
        total => Some(total.parse().ok()?),
    };
    Some((start, total))
}

fn retry_after(response: &reqwest::Response) -> Option<Duration> {
    let value = response.headers().get(RETRY_AFTER)?.to_str().ok()?;
    parse_retry_after(value, SystemTime::now())
}

/// 解析 `Retry-After`：秒数或 HTTP 日期，日期已过按 0 处理；最多等 `MAX_RETRY_AFTER`。
fn parse_retry_after(value: &str, now: SystemTime) -> Option<Duration> {
    let value = value.trim();
    let wait = match value.parse::<u64>() {
        Ok(seconds) => Duration::from_secs(seconds),
        Err(_) => httpdate::parse_http_date(value)
            .ok()?
            .duration_since(now)
            .unwrap_or(Duration::ZERO),
    };
    Some(wait.min(MAX_RETRY_AFTER))
}

/// 把 reqwest 错误转成简短说明：类别加最底层的原因（如「Connection reset by peer」）。
fn describe_reqwest_error(err: &reqwest::Error) -> String {
    let kind = if err.is_timeout() {
        "request timed out"
    } else if err.is_connect() {
        "failed to connect to server"
    } else if err.is_body() || err.is_decode() {
        "connection interrupted during transfer"
    } else {
        "request failed"
    };
    let mut root = None;
    let mut next = std::error::Error::source(err);
    while let Some(cause) = next {
        root = Some(cause);
        next = cause.source();
    }
    match root {
        Some(cause) => format!("{kind} ({cause})"),
        None => kind.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permanent_failures() {
        assert!(Failure::Http(404).is_permanent());
        assert!(Failure::Http(403).is_permanent());
        assert!(!Failure::Http(408).is_permanent());
        assert!(!Failure::Http(500).is_permanent());
        assert!(!Failure::Throttled { status: 429, retry_after: None }.is_permanent());
        assert!(!Failure::EarlyEof.is_permanent());
    }

    #[test]
    fn retry_after_accepts_seconds_and_http_dates() {
        let now = httpdate::parse_http_date("Wed, 21 Oct 2015 07:28:00 GMT").unwrap();
        assert_eq!(parse_retry_after(" 5 ", now), Some(Duration::from_secs(5)));
        assert_eq!(
            parse_retry_after("Wed, 21 Oct 2015 07:28:20 GMT", now),
            Some(Duration::from_secs(20))
        );
        // 日期已过：立即重试。
        assert_eq!(parse_retry_after("Wed, 21 Oct 2015 07:27:00 GMT", now), Some(Duration::ZERO));
        assert_eq!(parse_retry_after("3600", now), Some(MAX_RETRY_AFTER));
        assert_eq!(parse_retry_after("soon", now), None);
    }

    #[test]
    fn content_range_gives_start_and_total() {
        assert_eq!(parse_content_range("bytes 100-199/1000"), Some((100, Some(1000))));
        assert_eq!(parse_content_range("bytes 0-0/*"), Some((0, None)));
        assert_eq!(parse_content_range("items 0-1/2"), None);
    }

    #[test]
    fn responses_for_a_different_file_size_are_rejected() {
        let changed = |r: Result<u64, Failure>| matches!(r, Err(Failure::Changed(_)));
        // 206：总大小对得上才用，起点不对按忽略 Range 处理。
        assert_eq!(check_body(206, Some("bytes 10-99/100"), Some(90), 10, 100, false).unwrap(), 0);
        assert!(changed(check_body(206, Some("bytes 10-119/120"), Some(110), 10, 100, false)));
        assert!(check_body(206, Some("bytes 10-99/*"), None, 10, 100, false).is_ok());
        assert!(matches!(
            check_body(206, Some("bytes 0-99/100"), Some(100), 10, 100, false),
            Err(Failure::RangeIgnored { status: 206 })
        ));
        // 200：完整文件，长度要和开始时一样。
        assert!(changed(check_body(200, None, Some(120), 0, 100, false)));
        assert!(matches!(
            check_body(200, None, Some(100), 10, 100, false),
            Err(Failure::RangeIgnored { status: 200 })
        ));
        assert_eq!(check_body(200, None, Some(100), 10, 100, true).unwrap(), 10);
        // 大小未知时不核对。
        assert_eq!(check_body(200, None, None, 0, 0, false).unwrap(), 0);
    }

    #[tokio::test]
    async fn skipped_bytes_must_match_what_is_on_disk() {
        let path = std::env::temp_dir().join(format!("sl-verify-{}.bin", uuid::Uuid::new_v4()));
        std::fs::write(&path, b"0123456789\0\0\0\0\0").unwrap();
        let path_str = path.to_str().unwrap();
        // 只有 0..10 落了盘，10..15 还是空的，不参与核对。
        let flushed = [(0, 10)];

        let mut reader = None;
        assert!(
            verify_skipped(&mut reader, path_str, &flushed, 4, b"456789xyz")
                .await
                .is_ok()
        );
        let mut reader = None;
        let result = verify_skipped(&mut reader, path_str, &flushed, 4, b"45X789").await;
        assert!(matches!(result, Err(Failure::Changed(detail)) if detail.contains("byte 6")));
        // 没有落盘区间时不需要打开文件。
        let mut reader = None;
        assert!(
            verify_skipped(&mut reader, "/nonexistent", &[], 0, b"abc")
                .await
                .is_ok()
        );

        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn only_a_whole_file_response_can_be_skipped_ahead() {
        assert!(Failure::RangeIgnored { status: 200 }.is_full_response());
        assert!(!Failure::RangeIgnored { status: 206 }.is_full_response());
        assert!(!Failure::EarlyEof.is_full_response());
    }

    #[test]
    fn failure_messages_name_the_real_cause() {
        let throttled = Failure::Throttled { status: 429, retry_after: None };
        assert_eq!(throttled.to_string(), "rate limited by server (HTTP 429)");
        assert_eq!(
            Failure::RangeIgnored { status: 200 }.to_string(),
            "server did not honor the Range request (HTTP 200)"
        );
    }
}
