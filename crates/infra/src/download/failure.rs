//! 下载失败的结构化原因。
//!
//! infra 不决定用户语言：`DownloadSnapshot.error` 是英文诊断文本，只用于
//! 日志与排查；宿主应根据这里的类别和 HTTP 状态码生成面向用户的文案。

use std::time::Duration;

use crate::net::error::NetError;

/// 下载失败的类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadFailureKind {
    /// 服务器限流或暂时不可用（429 / 503），重试后仍然失败。
    RateLimited,
    /// 服务器上找不到该文件（404 / 410）。
    NotFound,
    /// 服务器拒绝访问（401 / 403）。
    AccessDenied,
    /// 服务器返回了其他错误状态码。
    ServerError,
    /// 服务器不支持按 Range 续传，下载无法完成。
    RangeUnsupported,
    /// 下载期间服务器上的文件发生了变化，从头重下后仍不一致。
    FileChanged,
    /// 网络连接失败、中断或长时间没有数据，重试后仍然失败。
    Network,
    /// 本地文件创建或写入失败。
    FileWrite,
    /// 下载完的文件和预期的 sha256 不一致。
    ChecksumMismatch,
    /// 下载被取消。
    Cancelled,
    /// 其他原因。
    Other,
}

/// 下载失败的原因：类别加上相关的 HTTP 状态码（如有）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DownloadFailure {
    pub kind: DownloadFailureKind,
    pub http_status: Option<u16>,
}

impl DownloadFailure {
    /// 与 HTTP 状态码无关的失败。
    pub fn new(kind: DownloadFailureKind) -> Self {
        Self { kind, http_status: None }
    }

    /// 按服务器返回的错误状态码归类。
    pub fn from_http_status(status: u16) -> Self {
        let kind = match status {
            429 | 503 => DownloadFailureKind::RateLimited,
            404 | 410 => DownloadFailureKind::NotFound,
            401 | 403 => DownloadFailureKind::AccessDenied,
            _ => DownloadFailureKind::ServerError,
        };
        Self { kind, http_status: Some(status) }
    }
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

/// 下载过程中可能发生的错误。
#[derive(Debug)]
pub enum DownloadError {
    /// HTTP 请求失败
    Reqwest(reqwest::Error),
    /// 本地文件读写失败
    Io(std::io::Error),
    /// 服务端返回了意外的状态码
    Response(u16, String),
    /// 网络层错误
    Net(NetError),
    /// 下载被主动取消
    Cancelled(String),
    /// 其他错误信息
    Message(String),
    /// 已归类的下载失败（`message` 为诊断文本）
    Failed {
        failure: DownloadFailure,
        message: String,
    },
}

impl DownloadError {
    /// 失败的结构化原因，供宿主生成面向用户的文案。
    pub fn failure(&self) -> DownloadFailure {
        match self {
            DownloadError::Failed { failure, .. } => *failure,
            DownloadError::Response(status, _)
            | DownloadError::Net(NetError::Response(status, _)) => {
                DownloadFailure::from_http_status(*status)
            }
            DownloadError::Reqwest(_)
            | DownloadError::Net(NetError::Timeout)
            | DownloadError::Net(NetError::Request(_)) => {
                DownloadFailure::new(DownloadFailureKind::Network)
            }
            DownloadError::Io(_) => DownloadFailure::new(DownloadFailureKind::FileWrite),
            DownloadError::Cancelled(_) | DownloadError::Net(NetError::Cancelled) => {
                DownloadFailure::new(DownloadFailureKind::Cancelled)
            }
            DownloadError::Net(_) | DownloadError::Message(_) => {
                DownloadFailure::new(DownloadFailureKind::Other)
            }
        }
    }
}

impl std::fmt::Display for DownloadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DownloadError::Reqwest(e) => write!(f, "请求错误: {}", e),
            DownloadError::Io(e) => write!(f, "IO 错误: {}", e),
            DownloadError::Response(code, body) => write!(f, "服务端返回 {}: {}", code, body),
            DownloadError::Net(e) => write!(f, "网络错误: {}", e),
            DownloadError::Cancelled(msg) => write!(f, "下载取消: {}", msg),
            DownloadError::Message(msg) => write!(f, "{}", msg),
            DownloadError::Failed { message, .. } => write!(f, "{}", message),
        }
    }
}

impl std::error::Error for DownloadError {}

impl From<reqwest::Error> for DownloadError {
    fn from(err: reqwest::Error) -> Self {
        DownloadError::Reqwest(err)
    }
}

impl From<std::io::Error> for DownloadError {
    fn from(err: std::io::Error) -> Self {
        DownloadError::Io(err)
    }
}

impl From<NetError> for DownloadError {
    fn from(err: NetError) -> Self {
        DownloadError::Net(err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_status_classification() {
        let kind = |status| DownloadFailure::from_http_status(status).kind;
        assert_eq!(kind(429), DownloadFailureKind::RateLimited);
        assert_eq!(kind(503), DownloadFailureKind::RateLimited);
        assert_eq!(kind(404), DownloadFailureKind::NotFound);
        assert_eq!(kind(403), DownloadFailureKind::AccessDenied);
        assert_eq!(kind(500), DownloadFailureKind::ServerError);
        assert_eq!(DownloadFailure::from_http_status(418).http_status, Some(418));
    }
}
