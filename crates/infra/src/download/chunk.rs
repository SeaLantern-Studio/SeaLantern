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
use tokio::io::{AsyncSeekExt, AsyncWriteExt, BufWriter, SeekFrom};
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
        .send();
    let mut response = tokio::time::timeout(stall, request)
        .await
        .map_err(|_| Failure::Stalled(stall))?
        .map_err(|err| Failure::Network(describe_reqwest_error(&err)))?;

    let mut skip =
        check_response(&response, start, ctx.accept_full_response.load(Ordering::Relaxed))?;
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
    let streamed = async {
        loop {
            let chunk = match tokio::time::timeout(stall, response.chunk()).await {
                Err(_) => return Err(Failure::Stalled(stall)),
                Ok(Err(err)) => return Err(Failure::Network(describe_reqwest_error(&err))),
                Ok(Ok(None)) => return Err(Failure::EarlyEof),
                Ok(Ok(Some(chunk))) => chunk,
            };

            // 完整文件的响应：先丢掉起点之前的字节。
            let skipped = skip.min(chunk.len() as u64);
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
        (result, Ok(())) => result,
    }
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
    let request = ctx.client.get_reqwest_client().get(&ctx.url).send();
    let mut response = tokio::time::timeout(stall, request)
        .await
        .map_err(|_| Failure::Stalled(stall))?
        .map_err(|err| Failure::Network(describe_reqwest_error(&err)))?;
    check_response(&response, 0, false)?;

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
/// - `accept_full_response`：服务器忽略 Range 返回完整文件时，是否跳过起点
///   之前的字节继续使用（否则视为 `RangeIgnored`）。
fn check_response(
    response: &reqwest::Response,
    start: u64,
    accept_full_response: bool,
) -> Result<u64, Failure> {
    let status = response.status();
    if status == StatusCode::PARTIAL_CONTENT {
        return match content_range_start(response) {
            Some(actual) if actual == start => Ok(0),
            _ => Err(Failure::RangeIgnored { status: status.as_u16() }),
        };
    }
    if status.is_success() {
        // 200 返回的是完整文件：从头下载时直接使用，否则要先跳过起点之前的部分。
        return if start == 0 || accept_full_response {
            Ok(start)
        } else {
            Err(Failure::RangeIgnored { status: status.as_u16() })
        };
    }
    if status == StatusCode::TOO_MANY_REQUESTS || status == StatusCode::SERVICE_UNAVAILABLE {
        return Err(Failure::Throttled {
            status: status.as_u16(),
            retry_after: retry_after(response),
        });
    }
    Err(Failure::Http(status.as_u16()))
}

/// 解析 `Content-Range: bytes <start>-<end>/<total>` 中的起点。
fn content_range_start(response: &reqwest::Response) -> Option<u64> {
    let value = response.headers().get(CONTENT_RANGE)?.to_str().ok()?;
    let range = value.trim().strip_prefix("bytes")?.trim_start();
    range.split('-').next()?.trim().parse().ok()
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
