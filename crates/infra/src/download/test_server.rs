//! 测试用的本地 HTTP 下载服务器。
//!
//! 只实现下载所需的最小 HTTP/1.1 子集（每个连接一个请求，`Connection: close`），
//! 可按配置模拟服务器的各种限制和故障：并发限制、限流、中途断开、卡住、
//! 忽略 Range、永久错误、限速、不给文件大小（分块传输）和中途换文件。
//! 第 0 个请求视为探测请求，不注入故障。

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
    /// 起点大于 0 的 Range 请求忽略 Range，返回 200 完整内容。
    pub ignore_range_offsets: bool,
    /// 同时处理的请求超过该数量时返回 429。
    pub max_concurrent: Option<usize>,
    /// 返回 429 时附带的 `Retry-After`（秒）。
    pub retry_after: Option<u64>,
    /// 探测之后的前 N 个请求返回 429。
    pub throttle_first: usize,
    /// 探测之后的所有请求都返回该状态码。
    pub status_after_probe: Option<u16>,
    /// 所有请求（含探测）都返回该状态码。
    pub status_always: Option<u16>,
    /// 探测之后的前 N 个响应在传输中途断开。
    pub disconnect_first: usize,
    /// 每个响应在传输中途断开的概率。
    pub disconnect_rate: f64,
    /// 每个响应在传输中途卡住（不再发送数据）的概率。
    pub stall_rate: f64,
    /// 每次写出的字节数。
    pub chunk_size: usize,
    /// 每次写出后的等待时间（用于限速、让连接保持更久）。
    pub chunk_delay: Duration,
    /// 不给 `Content-Length`，用分块传输返回完整内容（也不支持 Range）。
    pub chunked: bool,
    /// 第 N 个请求之后（不含第 N 个）改为提供这份内容，模拟服务器上的文件被替换。
    pub switch_to: Option<(usize, Arc<Vec<u8>>)>,
    /// 探测请求（`Range: bytes=0-0`）改用这份内容回答，模拟每次探测和下载
    /// 看到的都不是同一份文件。
    pub probe_sees: Option<Arc<Vec<u8>>>,
    /// 随机数种子。
    pub seed: u64,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            supports_range: true,
            ignore_range_offsets: false,
            max_concurrent: None,
            retry_after: None,
            throttle_first: 0,
            status_after_probe: None,
            status_always: None,
            disconnect_first: 0,
            disconnect_rate: 0.0,
            stall_rate: 0.0,
            chunk_size: 16 * 1024,
            chunk_delay: Duration::ZERO,
            chunked: false,
            switch_to: None,
            probe_sees: None,
            seed: 1,
        }
    }
}

/// 服务器统计。
#[derive(Debug, Default)]
pub struct Stats {
    /// 收到的请求总数（含探测）。
    pub requests: AtomicUsize,
    /// 正在处理的请求数。
    pub active: AtomicUsize,
    /// 同时处理请求数的峰值（不含被拒绝的请求）。
    pub max_served: AtomicUsize,
    /// 返回 429 / 错误状态码的请求数。
    pub rejected: AtomicUsize,
    /// 注入的断开 / 卡住次数。
    pub faults: AtomicUsize,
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

async fn serve(
    mut socket: TcpStream,
    data: &[u8],
    stats: &Stats,
    config: &ServerConfig,
) -> std::io::Result<()> {
    let Some(range) = read_request(&mut socket).await? else {
        return Ok(());
    };
    let index = stats.requests.fetch_add(1, Ordering::SeqCst);
    let active = stats.active.fetch_add(1, Ordering::SeqCst) + 1;
    let _guard = ActiveGuard(&stats.active);

    let is_probe = index == 0;
    let after_probe = index; // 探测之后的第几个请求（从 1 开始）

    if let Some(status) = config.status_always {
        return reject(&mut socket, stats, status, None).await;
    }
    if let Some(limit) = config.max_concurrent
        && active > limit
    {
        return reject(&mut socket, stats, 429, config.retry_after).await;
    }
    if !is_probe && after_probe <= config.throttle_first {
        return reject(&mut socket, stats, 429, config.retry_after).await;
    }
    if !is_probe && let Some(status) = config.status_after_probe {
        return reject(&mut socket, stats, status, None).await;
    }
    stats.max_served.fetch_max(active, Ordering::SeqCst);

    let data: &[u8] = match (&config.probe_sees, &config.switch_to) {
        (Some(other), _) if range == Some((0, Some(0))) => other,
        (_, Some((after, other))) if index > *after => other,
        _ => data,
    };
    let total = data.len();
    let honor_range = config.supports_range
        && !config.chunked
        && range.is_some_and(|(start, _)| !(config.ignore_range_offsets && start > 0));
    let (head, body) = match range.filter(|_| honor_range) {
        Some((start, end)) => {
            let end = end.unwrap_or(total - 1).min(total - 1);
            let head = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                end - start + 1,
                start,
                end,
                total
            );
            (head, &data[start..=end])
        }
        None if config.chunked => (
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
                .to_string(),
            data,
        ),
        None => (
            format!("HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"),
            data,
        ),
    };
    socket.write_all(head.as_bytes()).await?;

    // 探测请求和很小的响应不注入故障。
    let mut rng = Rng::new(config.seed ^ (index as u64).wrapping_mul(0x2545_F491_4F6C_DD1D));
    let mut cut_at = None;
    let mut stall = false;
    if !is_probe && body.len() > 1 {
        if after_probe <= config.disconnect_first || rng.chance(config.disconnect_rate) {
            cut_at = Some(rng.below(body.len()));
        } else if rng.chance(config.stall_rate) {
            cut_at = Some(rng.below(body.len()));
            stall = true;
        }
    }
    if cut_at.is_some() {
        stats.faults.fetch_add(1, Ordering::SeqCst);
    }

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

/// 读取请求头，返回 Range（`bytes=start-[end]`）。
async fn read_request(
    socket: &mut TcpStream,
) -> std::io::Result<Option<Option<(usize, Option<usize>)>>> {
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
    let range = text.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        if !name.trim().eq_ignore_ascii_case("range") {
            return None;
        }
        let spec = value.trim().strip_prefix("bytes=")?;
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
    Ok(Some(range))
}
