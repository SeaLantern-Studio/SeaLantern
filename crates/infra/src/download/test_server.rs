//! 测试用的本地 HTTP 下载服务器。
//!
//! 只实现下载所需的最小 HTTP/1.1 子集（每个连接一个请求，`Connection: close`），
//! 可按配置模拟服务器的各种限制和故障：并发限制、限流、中途断开、卡住、
//! 忽略 Range、只返回部分区间、永久错误、限速、不给文件大小（分块传输）和
//! 中途换文件。每份内容带一个按内容算出的强 ETag，带 `If-Match` 的请求
//! 对不上时返回 412。所有请求（包括第一条）都可能被注入故障。

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// 服务器行为配置。
#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// 是否支持 Range（否则一律返回 200 完整内容）。
    pub supports_range: bool,
    /// 是否在响应里写明是否支持 Range（`Accept-Ranges: bytes` / `none`）。
    pub advertise_ranges: bool,
    /// 起点大于 0 的 Range 请求忽略 Range，返回 200 完整内容。
    pub ignore_range_offsets: bool,
    /// 每个 206 响应最多返回多少字节（只返回请求范围的一部分）。
    pub max_range_len: Option<usize>,
    /// 是否给出 ETag（并按 `If-Match` 返回 412）。
    pub validators: bool,
    /// 是否给出 Last-Modified（按内容不同而不同，够老、算强校验信息）和 Date；
    /// 不理会 `If-Unmodified-Since`，模拟不按条件回 412 的服务器。
    pub last_modified: bool,
    /// 同时处理的请求超过该数量时返回 429。
    pub max_concurrent: Option<usize>,
    /// 返回 429 时附带的 `Retry-After`（秒）。
    pub retry_after: Option<u64>,
    /// 前 N 个请求返回 429。
    pub throttle_first: usize,
    /// 所有请求都返回该状态码。
    pub status_always: Option<u16>,
    /// 前 N 个响应在传输中途断开。
    pub disconnect_first: usize,
    /// 完整文件的响应（200）总是在传输中途断开。
    pub cut_full_responses: bool,
    /// 每个响应在传输中途断开的概率。
    pub disconnect_rate: f64,
    /// 每个响应在传输中途卡住（不再发送数据）的概率。
    pub stall_rate: f64,
    /// 前 N 个响应在传输中途卡住。
    pub stall_first: usize,
    /// 每次写出的字节数。
    pub chunk_size: usize,
    /// 每次写出后的等待时间（用于限速、让连接保持更久）。
    pub chunk_delay: Duration,
    /// 不给 `Content-Length`，用分块传输返回完整内容（也不支持 Range）。
    pub chunked: bool,
    /// 第 N 个请求之后（不含第 N 个，从 0 数）改为提供这份内容，模拟服务器上
    /// 的文件被替换。
    pub switch_to: Option<(usize, Arc<Vec<u8>>)>,
    /// 奇数编号的请求改用这份内容回答，模拟每次请求落到版本不同的节点。
    pub alternate: Option<Arc<Vec<u8>>>,
    /// 随机数种子。
    pub seed: u64,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            supports_range: true,
            advertise_ranges: true,
            ignore_range_offsets: false,
            max_range_len: None,
            validators: true,
            last_modified: false,
            max_concurrent: None,
            retry_after: None,
            throttle_first: 0,
            status_always: None,
            disconnect_first: 0,
            cut_full_responses: false,
            disconnect_rate: 0.0,
            stall_rate: 0.0,
            stall_first: 0,
            chunk_size: 16 * 1024,
            chunk_delay: Duration::ZERO,
            chunked: false,
            switch_to: None,
            alternate: None,
            seed: 1,
        }
    }
}

/// 服务器统计。
#[derive(Debug, Default)]
pub struct Stats {
    /// 收到的请求总数。
    pub requests: AtomicUsize,
    /// 正在处理的请求数。
    pub active: AtomicUsize,
    /// 同时处理请求数的峰值（不含被拒绝的请求）。
    pub max_served: AtomicUsize,
    /// 返回 429 / 412 / 错误状态码的请求数。
    pub rejected: AtomicUsize,
    /// 因 `If-Match` 对不上返回 412 的请求数。
    pub precondition_failed: AtomicUsize,
    /// 注入的断开 / 卡住次数。
    pub faults: AtomicUsize,
    /// 因 `max_range_len` 只返回了请求范围一部分的响应数。
    pub partial_responses: AtomicUsize,
}

pub struct TestServer {
    pub url: String,
    pub data: Arc<Vec<u8>>,
    pub stats: Arc<Stats>,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl TestServer {
    pub async fn start(data: Vec<u8>, config: ServerConfig) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test server");
        let url = format!("http://{}/file.bin", listener.local_addr().unwrap());
        let data = Arc::new(data);
        let stats = Arc::new(Stats::default());
        let config = Arc::new(config);

        let handle = {
            let (data, stats) = (Arc::clone(&data), Arc::clone(&stats));
            tokio::spawn(async move {
                while let Ok((socket, _)) = listener.accept().await {
                    let (data, stats, config) =
                        (Arc::clone(&data), Arc::clone(&stats), Arc::clone(&config));
                    tokio::spawn(async move {
                        let _ = serve(socket, &data, &stats, &config).await;
                    });
                }
            })
        };
        Self { url, data, stats, handle }
    }

    pub fn requests(&self) -> usize {
        self.stats.requests.load(Ordering::SeqCst)
    }
}

/// 一份内容的强 ETag。
/// `last_modified` 打开时响应里的 Date，比任何 Last-Modified 都晚一天以上。
const SERVER_DATE: &str = "Sat, 01 Jan 2000 00:00:00 GMT";

/// 按内容算出的 Last-Modified：内容不同，时间（大概率）不同，都在 1999 年内。
pub fn last_modified_of(data: &[u8]) -> String {
    let digest = crate::fs::sha256_hex(data);
    let seconds = u64::from_str_radix(&digest[..8], 16).unwrap_or(0) % (360 * 24 * 3600);
    let at = std::time::UNIX_EPOCH + Duration::from_secs(915_148_800 + seconds);
    httpdate::fmt_http_date(at)
}

pub fn etag_of(data: &[u8]) -> String {
    format!("\"{}\"", &crate::fs::sha256_hex(data)[..16])
}

/// 请求结束时递减活跃计数。
struct ActiveGuard<'a>(&'a AtomicUsize);

impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// xorshift64：测试里够用的确定性随机数。
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn chance(&mut self, probability: f64) -> bool {
        (self.next_u64() as f64 / u64::MAX as f64) < probability
    }

    fn below(&mut self, bound: usize) -> usize {
        if bound == 0 {
            0
        } else {
            (self.next_u64() % bound as u64) as usize
        }
    }
}

/// 请求里下载关心的部分。
struct Request {
    range: Option<(usize, Option<usize>)>,
    if_match: Option<String>,
}

async fn serve(
    mut socket: TcpStream,
    data: &[u8],
    stats: &Stats,
    config: &ServerConfig,
) -> std::io::Result<()> {
    let Some(request) = read_request(&mut socket).await? else {
        return Ok(());
    };
    let index = stats.requests.fetch_add(1, Ordering::SeqCst);
    let active = stats.active.fetch_add(1, Ordering::SeqCst) + 1;
    let _guard = ActiveGuard(&stats.active);

    if let Some(status) = config.status_always {
        return reject(&mut socket, stats, status, None).await;
    }
    if let Some(limit) = config.max_concurrent
        && active > limit
    {
        return reject(&mut socket, stats, 429, config.retry_after).await;
    }
    if index < config.throttle_first {
        return reject(&mut socket, stats, 429, config.retry_after).await;
    }

    let data: &[u8] = match (&config.alternate, &config.switch_to) {
        (Some(other), _) if index % 2 == 1 => other,
        (_, Some((after, other))) if index > *after => other,
        _ => data,
    };
    let etag = etag_of(data);
    if config.validators
        && let Some(expected) = &request.if_match
        && *expected != etag
    {
        stats.precondition_failed.fetch_add(1, Ordering::SeqCst);
        return reject(&mut socket, stats, 412, None).await;
    }
    stats.max_served.fetch_max(active, Ordering::SeqCst);

    let (head, body, full) = response_head(&request, data, &etag, config, stats);
    socket.write_all(head.as_bytes()).await?;
    let (cut_at, stall) = plan_fault(config, index, body.len(), full);
    if cut_at.is_some() {
        stats.faults.fetch_add(1, Ordering::SeqCst);
    }
    write_body(&mut socket, body, cut_at, stall, config).await
}

/// 拼响应头：按配置和请求决定回 206（只给请求的范围）、分块传输还是 200 全文。
/// 返回响应头、要发的内容，以及发的是不是完整内容。
fn response_head<'a>(
    request: &Request,
    data: &'a [u8],
    etag: &str,
    config: &ServerConfig,
    stats: &Stats,
) -> (String, &'a [u8], bool) {
    let total = data.len();
    let honor_range = config.supports_range
        && !config.chunked
        && total > 0
        && request
            .range
            .is_some_and(|(start, _)| !(config.ignore_range_offsets && start > 0));
    let mut extra = String::new();
    if config.validators {
        extra.push_str(&format!("ETag: {etag}\r\n"));
    }
    if config.last_modified {
        extra.push_str(&format!(
            "Last-Modified: {}\r\nDate: {SERVER_DATE}\r\n",
            last_modified_of(data)
        ));
    }
    if config.advertise_ranges && !config.chunked {
        let value = if config.supports_range {
            "bytes"
        } else {
            "none"
        };
        extra.push_str(&format!("Accept-Ranges: {value}\r\n"));
    }
    let (head, body, full) = match request.range.filter(|_| honor_range) {
        Some((start, end)) => {
            let mut end = end.unwrap_or(total - 1).min(total - 1);
            if let Some(max) = config.max_range_len
                && end > start + max.max(1) - 1
            {
                end = start + max.max(1) - 1;
                stats.partial_responses.fetch_add(1, Ordering::SeqCst);
            }
            let head = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\n{extra}Connection: close\r\n\r\n",
                end - start + 1,
                start,
                end,
                total
            );
            (head, &data[start..=end], false)
        }
        None if config.chunked => (
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
                .to_string(),
            data,
            true,
        ),
        None => (
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\n{extra}Connection: close\r\n\r\n"
            ),
            data,
            true,
        ),
    };
    (head, body, full)
}

/// 决定这次响应要不要注入故障：返回从第几个字节起停止发送，以及停下后是
/// 卡住（保持连接不再发送）还是直接断开。
fn plan_fault(
    config: &ServerConfig,
    index: usize,
    body_len: usize,
    full: bool,
) -> (Option<usize>, bool) {
    // 很小的响应不注入故障。
    let mut rng = Rng::new(config.seed ^ (index as u64).wrapping_mul(0x2545_F491_4F6C_DD1D));
    let mut cut_at = None;
    let mut stall = false;
    if body_len > 1 {
        if index < config.disconnect_first
            || (full && config.cut_full_responses)
            || rng.chance(config.disconnect_rate)
        {
            cut_at = Some(1 + rng.below(body_len - 1));
        } else if index < config.stall_first || rng.chance(config.stall_rate) {
            cut_at = Some(rng.below(body_len));
            stall = true;
        }
    }
    (cut_at, stall)
}

/// 按块写响应体：写到 `cut_at`（没有就写完）为止，`stall` 时之后卡住不动。
async fn write_body(
    socket: &mut TcpStream,
    body: &[u8],
    cut_at: Option<usize>,
    stall: bool,
    config: &ServerConfig,
) -> std::io::Result<()> {
    let limit = cut_at.unwrap_or(body.len());
    let mut peek = [0u8; 1];
    for piece in body[..limit].chunks(config.chunk_size.max(1)) {
        // 客户端读够数据后会主动断开；及时停止，活跃计数才能反映真实连接数。
        if matches!(socket.try_read(&mut peek), Ok(0)) {
            return Ok(());
        }
        if config.chunked {
            socket
                .write_all(format!("{:x}\r\n", piece.len()).as_bytes())
                .await?;
            socket.write_all(piece).await?;
            socket.write_all(b"\r\n").await?;
        } else {
            socket.write_all(piece).await?;
        }
        if !config.chunk_delay.is_zero() {
            tokio::time::sleep(config.chunk_delay).await;
        }
    }
    if stall {
        // 卡住：保持连接但不再发送，直到客户端放弃（读到 EOF）。
        let mut buf = [0u8; 64];
        let _ = tokio::time::timeout(Duration::from_secs(30), socket.read(&mut buf)).await;
    }
    if config.chunked && cut_at.is_none() {
        socket.write_all(b"0\r\n\r\n").await?;
    }
    // 断开：直接丢弃 socket；Content-Length 未满足（分块传输缺结束块），
    // 客户端会读到提前结束。
    Ok(())
}

async fn reject(
    socket: &mut TcpStream,
    stats: &Stats,
    status: u16,
    retry_after: Option<u64>,
) -> std::io::Result<()> {
    stats.rejected.fetch_add(1, Ordering::SeqCst);
    let retry = retry_after
        .map(|s| format!("Retry-After: {s}\r\n"))
        .unwrap_or_default();
    let head = format!(
        "HTTP/1.1 {status} Rejected\r\nContent-Length: 0\r\n{retry}Connection: close\r\n\r\n"
    );
    socket.write_all(head.as_bytes()).await
}

/// 读取请求头，取出 Range（`bytes=start-[end]`）和 If-Match。
async fn read_request(socket: &mut TcpStream) -> std::io::Result<Option<Request>> {
    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 1024];
    loop {
        let n = socket.read(&mut tmp).await?;
        if n == 0 {
            return Ok(None);
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() > 16 * 1024 {
            break;
        }
    }
    let text = String::from_utf8_lossy(&buf);
    let header = |wanted: &str| {
        text.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case(wanted)
                .then(|| value.trim().to_string())
        })
    };
    let range = header("range").and_then(|value| {
        let spec = value.strip_prefix("bytes=")?.to_string();
        let (start, end) = spec.split_once('-')?;
        let start = start.trim().parse().ok()?;
        let end = end.trim();
        Some((
            start,
            if end.is_empty() {
                None
            } else {
                end.parse().ok()
            },
        ))
    });
    Ok(Some(Request { range, if_match: header("if-match") }))
}
