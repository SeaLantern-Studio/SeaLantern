//! 下载失败的结构化原因。
//!
//! infra 不决定用户语言：`DownloadSnapshot.error` 是英文诊断文本，只用于
//! 日志与排查；宿主应根据这里的类别和 HTTP 状态码生成面向用户的文案。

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
