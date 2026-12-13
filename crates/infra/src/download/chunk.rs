//! 单条连接的下载。
//!
//! 连接从所属段的当前位置请求到文件末尾（开放区间），收到的数据先向
//! `SegmentPlan` 认领再写入文件；段的终点被调度器缩短后，写到终点就主动
//! 断开。服务器只返回了一部分（`Content-Range` 的结束位置在文件末尾之前）时，
//! 读满这一部分算正常结束，接着请求剩下的部分。连接只负责传输和报告结果，
//! 是否重试、并发多少由调度器决定。
//!
//! 这一轮要停止时（任务取消、出错或从头重下），连接在网络等待处收到停止
//! 信号，把已收到的数据落盘后自己退出，不会被中途掐断。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::header::RANGE;
use tokio::fs::OpenOptions;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufWriter, SeekFrom};
use tokio::sync::mpsc::UnboundedSender;
use tokio_util::sync::CancellationToken;

use crate::download::failure::{DownloadFailure, DownloadFailureKind};
use crate::download::limits::ConnectionPermit;
use crate::download::response::{Accepted, Validator, check_response};
use crate::download::segments::{SegmentId, SegmentPlan};
use crate::download::status::DownloadStatus;
use crate::net::client::NetClient;
use crate::net::error::NetError;
use crate::observability;

/// 累计多少字节后再更新一次共享进度，减少原子操作。
const PROGRESS_FLUSH_BYTES: u64 = 256 * 1024;

/// 下载请求的整体超时，覆盖客户端默认的 120 秒。
///
/// 客户端的整体超时从发出请求一直算到响应体读完，大文件或慢速镜像一条
/// 连接往往要读几分钟，会被中途切断（不支持 Range 时只能从头重下，永远
/// 下不完）。卡住由 `stall_timeout` 和客户端的读超时判断，这里只防止
/// 请求无限期挂着。
pub(crate) const DOWNLOAD_REQUEST_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);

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

/// 取当前客户端的函数，每次发请求前调用（跟随代理设置的变化）。
pub(crate) type Clients = Arc<dyn Fn() -> Result<NetClient, NetError> + Send + Sync>;

/// 一轮分段下载内所有连接共享的上下文。
pub(crate) struct DownloadContext {
    /// 每次发请求前从这里取当前的客户端。
    pub clients: Clients,
    pub url: String,
    /// 这一轮独占的临时文件。
    pub path: PathBuf,
    pub total_size: u64,
    pub status: Arc<DownloadStatus>,
    pub(super) plan: Arc<Mutex<SegmentPlan>>,
    pub config: SegmentConfig,
    /// 这一轮第一条响应的强校验信息，范围请求据此带上条件。
    pub validator: Validator,
    /// 这一轮的停止信号（任务取消时也会触发）。
    pub stop: CancellationToken,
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
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        clients: Clients,
        url: &str,
        path: PathBuf,
        total_size: u64,
        status: Arc<DownloadStatus>,
        config: SegmentConfig,
        validator: Validator,
        stop: CancellationToken,
    ) -> Self {
        let plan = Arc::new(Mutex::new(SegmentPlan::new(total_size)));
        status.attach_plan(Arc::clone(&plan));
        Self {
            clients,
            url: url.to_string(),
            path,
            total_size,
            status,
            plan,
            config,
            validator,
            stop,
            live_connections: AtomicUsize::new(0),
            peak_connections: AtomicUsize::new(0),
            accept_full_response: AtomicBool::new(false),
        }
    }

    /// 取当前的客户端；取不到时按网络错误处理（会重试）。
    fn client(&self) -> Result<NetClient, Failure> {
        (self.clients)().map_err(|err| Failure::Network(format!("no network client: {err}")))
    }

    pub(super) fn plan(&self) -> std::sync::MutexGuard<'_, SegmentPlan> {
        // 持锁期间只做纯计算，不会 panic；即便中毒，计划状态也仍然可用。
        self.plan
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// 这次失败要不要不计数、马上用当前的客户端重试：不是取消、不是 404 这类
/// 永久失败，而且这次用的客户端（世代 `revision`）已经被换掉了（如改了代理）。
/// 这种失败多半是旧代理造成的；404 这类和走哪个代理无关，照旧处理。
/// 取不到当前客户端时按没换处理。
pub(super) fn retry_uncounted(clients: &Clients, failure: &Failure, revision: u64) -> bool {
    !matches!(failure, Failure::Stopped)
        && !failure.is_permanent()
        && clients().is_ok_and(|current| current.revision() != revision)
}

/// 不计数的重试（见 [`retry_uncounted`]）要等多久：服务器要求的等待照旧，否则
/// 马上重试。同时记一条调试日志；`start` 是失败的那一段的起点（第一条请求没有）。
pub(super) fn uncounted_retry_delay(url: &str, start: Option<u64>, failure: &Failure) -> Duration {
    tracing::debug!(
        target: observability::DOWNLOAD_TARGET,
        url = %url,
        start,
        reason = %failure,
        "request used an outdated network client; retrying with the current one"
    );
    failure.retry_after().unwrap_or(Duration::ZERO)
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
        /// 这次失败不计数、马上重试（见 [`retry_uncounted`]：不是取消、不是永久
        /// 失败、用的客户端已经被换掉）。
        retry_uncounted: bool,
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
    /// 服务器上的文件和这一轮开始时不是同一份（大小、ETag 或内容对不上，
    /// 或者服务器回了 412 / 416）。
    Changed(String),
    /// 这一轮已停止，连接落盘后退出。
    Stopped,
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
            Failure::Stopped => DownloadFailure::new(DownloadFailureKind::Cancelled),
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
            Failure::Stopped => write!(f, "download stopped"),
        }
    }
}

/// 已经检查过、可以直接读的响应（这一轮的第一条响应）。
pub(super) struct OpenResponse {
    pub response: reqwest::Response,
    pub accepted: Accepted,
    /// 发这个请求的客户端的世代。
    pub client_revision: u64,
}

/// 运行一条连接，结束后向调度器报告结果。
///
/// `initial` 是已经收到的响应（这一轮第一条连接复用第一条请求的响应），
/// 没有时自己发范围请求。`permit` 是这条连接占用的连接数名额，连接退出时归还。
pub(super) async fn run_segment(
    ctx: Arc<DownloadContext>,
    id: SegmentId,
    start: u64,
    initial: Option<OpenResponse>,
    permit: ConnectionPermit,
    events: UnboundedSender<WorkerEvent>,
) {
    let live = ctx.live_connections.fetch_add(1, Ordering::SeqCst) + 1;
    ctx.peak_connections.fetch_max(live, Ordering::SeqCst);
    let mut connected = false;
    let mut progressed = false;
    let mut client_revision = initial.as_ref().map(|open| open.client_revision);
    // transfer 返回时响应已被丢弃，连接随之断开。
    let result = transfer(
        &ctx,
        id,
        start,
        initial,
        &events,
        &mut connected,
        &mut progressed,
        &mut client_revision,
    )
    .await;
    ctx.live_connections.fetch_sub(1, Ordering::SeqCst);
    drop(permit);
    let event = match result {
        Ok(()) => {
            observability::chunk_completed(&ctx.url, start, ctx.total_size - 1);
            WorkerEvent::Finished
        }
        Err(failure) => {
            let uncounted = client_revision
                .is_some_and(|revision| retry_uncounted(&ctx.clients, &failure, revision));
            WorkerEvent::Failed {
                id,
                failure,
                connected,
                progressed,
                retry_uncounted: uncounted,
            }
        }
    };
    // 调度器已退出（任务结束或取消）时发送失败，忽略即可。
    let _ = events.send(event);
}

/// 等待一个网络操作；卡住超时或这一轮停止时提前返回。
async fn network<T>(
    stop: &CancellationToken,
    stall: Duration,
    future: impl Future<Output = Result<T, reqwest::Error>>,
) -> Result<T, Failure> {
    tokio::select! {
        biased;
        _ = stop.cancelled() => Err(Failure::Stopped),
        result = tokio::time::timeout(stall, future) => match result {
            Err(_) => Err(Failure::Stalled(stall)),
            Ok(Err(err)) => Err(Failure::Network(describe_reqwest_error(&err))),
            Ok(Ok(value)) => Ok(value),
        },
    }
}

/// 一次响应读到哪里结束。
enum Streamed {
    /// 段已写完（或被切短）。
    Finished,
    /// 服务器声明的这一部分读满了，段还有剩余，要接着请求。
    EndOfPart,
}

/// `client_revision` 记下最近一次请求用的客户端世代，失败时据此判断是不是
/// 用了已经被换掉的客户端；还没发出请求就失败时为 `None`。
#[allow(clippy::too_many_arguments)]
async fn transfer(
    ctx: &DownloadContext,
    id: SegmentId,
    start: u64,
    mut initial: Option<OpenResponse>,
    events: &UnboundedSender<WorkerEvent>,
    connected: &mut bool,
    progressed: &mut bool,
    client_revision: &mut Option<u64>,
) -> Result<(), Failure> {
    observability::chunk_started(&ctx.url, start, ctx.total_size - 1);
    let stall = ctx.config.stall_timeout;
    let mut writer: Option<BufWriter<tokio::fs::File>> = None;
    let mut unreported = 0u64;
    let mut written = start;

    let streamed = async {
        loop {
            let (mut response, accepted) = match initial.take() {
                Some(open) => (open.response, open.accepted),
                None => {
                    // 每次发请求前取当前的客户端：改了代理之后，续传走新代理。
                    let client = ctx.client()?;
                    *client_revision = Some(client.revision());
                    let request = client
                        .get_reqwest_client()
                        .get(&ctx.url)
                        .header(RANGE, format!("bytes={}-{}", written, ctx.total_size - 1))
                        .timeout(DOWNLOAD_REQUEST_TIMEOUT);
                    let response =
                        network(&ctx.stop, stall, ctx.validator.apply(request).send()).await?;
                    let accepted = check_response(
                        &response,
                        written,
                        ctx.total_size,
                        ctx.accept_full_response.load(Ordering::Relaxed),
                        &ctx.validator,
                    )?;
                    (response, accepted)
                }
            };
            let mut skip = accepted.skip;
            // 要跳过的开头里已经落盘的部分，逐字节核对，确认是同一份文件。
            let verify = if skip > 0 {
                ctx.plan().flushed_ranges()
            } else {
                Vec::new()
            };
            let mut reader = None;
            if !*connected {
                ctx.plan().mark_connected(id);
                *connected = true;
                let _ = events.send(WorkerEvent::Connected);
            }
            let writer = match &mut writer {
                Some(writer) => writer,
                None => {
                    let file = OpenOptions::new()
                        .write(true)
                        .open(&ctx.path)
                        .await
                        .map_err(Failure::Io)?;
                    writer.insert(BufWriter::with_capacity(128 * 1024, file))
                }
            };
            writer
                .seek(SeekFrom::Start(written))
                .await
                .map_err(Failure::Io)?;
            let request_start = written;

            let outcome = loop {
                let Some(chunk) = network(&ctx.stop, stall, response.chunk()).await? else {
                    // 读满了服务器声明的部分：正常结束，接着请求剩下的。
                    if accepted.end.is_some_and(|end| written == end + 1) && written > request_start
                    {
                        break Streamed::EndOfPart;
                    }
                    return Err(Failure::EarlyEof);
                };

                // 完整文件的响应：先丢掉起点之前的字节（丢之前核对已落盘的部分）。
                let skipped = skip.min(chunk.len() as u64);
                if skipped > 0 {
                    let offset = written - skip;
                    verify_skipped(
                        &mut reader,
                        &ctx.path,
                        &verify,
                        offset,
                        &chunk[..skipped as usize],
                    )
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
                    break Streamed::Finished;
                }
            };
            match outcome {
                Streamed::Finished => return Ok(()),
                Streamed::EndOfPart => continue,
            }
        }
    }
    .await;

    // 无论成败都先落盘再报告，调度器据此重新分配的区间才不会和未写入的数据重叠。
    let flushed = match &mut writer {
        Some(writer) => writer.flush().await,
        None => Ok(()),
    };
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
    path: &std::path::Path,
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

/// 文件大小未知时整份下载一次：从头写到响应结束为止。
///
/// 没有总大小就无法分段，也无法续传；失败后由调用方决定是否从头重来。
/// `response` 是已经检查过的响应。`progressed` 表示这次写入过数据。
pub(super) async fn stream_whole(
    ctx: &StreamContext,
    mut response: reqwest::Response,
    progressed: &mut bool,
) -> Result<(), Failure> {
    let stall = ctx.config.stall_timeout;
    let file = OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(&ctx.path)
        .await
        .map_err(Failure::Io)?;
    let mut writer = BufWriter::with_capacity(128 * 1024, file);

    let mut unreported = 0u64;
    let streamed = async {
        loop {
            let Some(chunk) = network(&ctx.stop, stall, response.chunk()).await? else {
                return Ok(());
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
    /// 这一轮独占的临时文件。
    pub path: PathBuf,
    pub status: Arc<DownloadStatus>,
    pub config: SegmentConfig,
    /// 任务取消时触发。
    pub stop: CancellationToken,
}

fn add_progress(status: &DownloadStatus, bytes: u64) {
    if bytes > 0 {
        status.downloaded.fetch_add(bytes, Ordering::Relaxed);
    }
}

/// 发出一个请求并等它的响应头；卡住超时或停止时提前返回。
pub(super) async fn send(
    stop: &CancellationToken,
    stall: Duration,
    request: reqwest::RequestBuilder,
) -> Result<reqwest::Response, Failure> {
    network(stop, stall, request.timeout(DOWNLOAD_REQUEST_TIMEOUT).send()).await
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
        assert!(!Failure::Changed(String::new()).is_permanent());
    }

    #[tokio::test]
    async fn skipped_bytes_must_match_what_is_on_disk() {
        let path = std::env::temp_dir().join(format!("sl-verify-{}.bin", uuid::Uuid::new_v4()));
        std::fs::write(&path, b"0123456789\0\0\0\0\0").unwrap();
        // 只有 0..10 落了盘，10..15 还是空的，不参与核对。
        let flushed = [(0, 10)];

        let mut reader = None;
        assert!(
            verify_skipped(&mut reader, &path, &flushed, 4, b"456789xyz")
                .await
                .is_ok()
        );
        let mut reader = None;
        let result = verify_skipped(&mut reader, &path, &flushed, 4, b"45X789").await;
        assert!(matches!(result, Err(Failure::Changed(detail)) if detail.contains("byte 6")));
        // 没有落盘区间时不需要打开文件。
        let mut reader = None;
        assert!(
            verify_skipped(&mut reader, std::path::Path::new("/nonexistent"), &[], 0, b"abc")
                .await
                .is_ok()
        );

        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn only_retryable_failures_on_a_replaced_client_are_uncounted() {
        let current = NetClient::from_config(&Default::default())
            .unwrap()
            .with_revision(2);
        let clients: Clients = Arc::new(move || Ok(current.clone()));
        let reset = Failure::Network("connection reset".into());
        assert!(retry_uncounted(&clients, &reset, 1), "客户端已被换掉：不计数");
        assert!(!retry_uncounted(&clients, &reset, 2), "还是当前的客户端：照常计数");
        assert!(!retry_uncounted(&clients, &Failure::Http(404), 1), "404 换代理也不会变");
        assert!(!retry_uncounted(&clients, &Failure::Stopped, 1), "取消不重试");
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
