//! 解读下载响应：服务器给出的文件信息、分段支持、版本校验信息，以及
//! 一个响应能不能用。

use std::time::{Duration, SystemTime};

use reqwest::StatusCode;
use reqwest::header::{
    ACCEPT_RANGES, CONTENT_RANGE, DATE, ETAG, HeaderMap, IF_MATCH, IF_UNMODIFIED_SINCE,
    LAST_MODIFIED, RETRY_AFTER,
};

use crate::download::failure::Failure;

/// `Retry-After` 最多等待多久，避免服务器给出过长的等待时间。
const MAX_RETRY_AFTER: Duration = Duration::from_secs(60);

/// Last-Modified 至少早于响应时间多久才算强校验信息（同 Chromium）：
/// 一分钟内刚改过的文件可能在同一秒内又被改，时间对不出差别。
const STRONG_LAST_MODIFIED_AGE: Duration = Duration::from_secs(60);

/// 服务器是否支持按范围请求。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RangeSupport {
    /// 写明支持（`Accept-Ranges: bytes` 或返回了 206）。
    Supported,
    /// 没写；先当作可能支持，试开第二条连接，服务器不按范围回应就退回单连接。
    Unknown,
    /// 写明不支持（`Accept-Ranges: none`）。
    Unsupported,
}

/// 判断文件版本用的强校验信息，来自这一轮的第一条响应。
///
/// 之后的范围请求带上 `If-Match` / `If-Unmodified-Since`，服务器上的文件
/// 变了就会回 412；也自己比对响应里的 ETag 和 Last-Modified（同 Chromium
/// 续传时的检查），防止服务器忽略条件。响应里没带的那一项不比对。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Validator {
    /// 强 ETag（不以 `W/` 开头），原样保留引号。
    pub etag: Option<String>,
    /// 强 Last-Modified（原文）。
    pub last_modified: Option<String>,
}

impl Validator {
    pub fn from_headers(headers: &HeaderMap) -> Self {
        let text = |name| {
            headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
        };
        let etag = text(ETAG)
            .filter(|tag| !tag.is_empty() && !tag.starts_with("W/"))
            .map(str::to_string);
        let last_modified = text(LAST_MODIFIED).and_then(|modified| {
            let at = httpdate::parse_http_date(modified).ok()?;
            let date = httpdate::parse_http_date(text(DATE)?).ok()?;
            let age = date.duration_since(at).ok()?;
            (age >= STRONG_LAST_MODIFIED_AGE).then(|| modified.to_string())
        });
        Self { etag, last_modified }
    }

    /// 有没有任何可用的校验信息。
    pub fn is_some(&self) -> bool {
        self.etag.is_some() || self.last_modified.is_some()
    }

    /// 给范围请求加上条件：文件变了服务器就回 412。
    pub fn apply(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let mut request = request;
        if let Some(etag) = &self.etag {
            request = request.header(IF_MATCH, etag);
        }
        if let Some(modified) = &self.last_modified {
            request = request.header(IF_UNMODIFIED_SINCE, modified);
        }
        request
    }

    /// 自己比对成功响应里的 ETag 和 Last-Modified：服务器可能不理会条件。
    fn check(&self, headers: &HeaderMap) -> Result<(), Failure> {
        let text = |name| {
            headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
        };
        if let (Some(expected), Some(actual)) = (&self.etag, text(ETAG))
            && actual != expected
        {
            return Err(Failure::Changed(format!(
                "server now reports ETag {actual}, expected {expected}"
            )));
        }
        if let (Some(expected), Some(actual)) = (&self.last_modified, text(LAST_MODIFIED))
            && !same_http_date(expected, actual)
        {
            return Err(Failure::Changed(format!(
                "server now reports Last-Modified {actual}, expected {expected}"
            )));
        }
        Ok(())
    }
}

/// 两个 HTTP 日期是不是同一时刻；有一个解析不了就按原文比。
fn same_http_date(a: &str, b: &str) -> bool {
    match (httpdate::parse_http_date(a), httpdate::parse_http_date(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// 第一条响应给出的文件信息。
#[derive(Debug, Clone)]
pub(crate) struct RemoteInfo {
    /// 文件大小；服务器没给出时为 `None`。
    pub total_size: Option<u64>,
    pub range: RangeSupport,
    pub validator: Validator,
}

impl RemoteInfo {
    pub fn from_response(response: &reqwest::Response) -> Self {
        let headers = response.headers();
        let partial = response.status() == StatusCode::PARTIAL_CONTENT;
        let total_size = if partial {
            content_range(headers).and_then(|range| range.total)
        } else {
            response.content_length()
        };
        let accept = headers
            .get(ACCEPT_RANGES)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.trim().to_ascii_lowercase());
        let range = match accept.as_deref() {
            _ if partial => RangeSupport::Supported,
            Some("bytes") => RangeSupport::Supported,
            Some("none") => RangeSupport::Unsupported,
            _ => RangeSupport::Unknown,
        };
        Self {
            total_size,
            range,
            validator: Validator::from_headers(headers),
        }
    }
}

/// 一个可以用的响应。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Accepted {
    /// 要先丢掉的开头字节数（服务器忽略范围、返回完整文件时）。
    pub skip: u64,
    /// 服务器声明这个响应到哪里结束（含）；为 `None` 时到文件末尾。
    pub end: Option<u64>,
}

/// 检查服务器是否返回了从 `start` 开始的数据。
///
/// - `total_size`：这一轮的文件大小，0 表示未知（不核对）
/// - `accept_full_response`：服务器忽略范围返回完整文件时，是否跳过起点
///   之前的字节继续使用（否则视为 `RangeIgnored`）
pub(super) fn check_response(
    response: &reqwest::Response,
    start: u64,
    total_size: u64,
    accept_full_response: bool,
    validator: &Validator,
) -> Result<Accepted, Failure> {
    let status = response.status();
    if status.is_success() {
        validator.check(response.headers())?;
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
    check_error_status(status.as_u16(), retry_after(response.headers()))
}

/// 错误状态码对应的失败原因（总是返回 `Err`）。
pub(super) fn check_error_status(
    status: u16,
    retry_after: Option<Duration>,
) -> Result<Accepted, Failure> {
    Err(match status {
        429 | 503 => Failure::Throttled { status, retry_after },
        // 带条件的范围请求：服务器上的文件已经不是这一轮开始时那份。
        412 => Failure::Changed("server reports the file has changed (HTTP 412)".to_string()),
        // 请求的范围超出了服务器上文件的大小：文件变了（变小了）。
        416 => {
            Failure::Changed("requested range is beyond the file on server (HTTP 416)".to_string())
        }
        status => Failure::Http(status),
    })
}

/// 检查成功响应的内容是否可用，参数见 `check_response`。
///
/// 响应里的文件大小（206 的 `Content-Range` 总大小、200 的 `Content-Length`）
/// 和这一轮开始时不同，说明服务器上已经换了文件（比如镜像站的不同节点版本
/// 不同），和已下载的部分拼在一起会得到坏文件。
pub(super) fn check_body(
    status: u16,
    content_range: Option<&str>,
    content_length: Option<u64>,
    start: u64,
    total_size: u64,
    accept_full_response: bool,
) -> Result<Accepted, Failure> {
    let changed = |reported: u64| {
        Failure::Changed(format!("server now reports {reported} bytes, expected {total_size}"))
    };
    if status == StatusCode::PARTIAL_CONTENT.as_u16() {
        let Some(range) = content_range.and_then(parse_content_range) else {
            return Err(Failure::RangeIgnored { status });
        };
        if let Some(total) = range.total
            && total_size > 0
            && total != total_size
        {
            return Err(changed(total));
        }
        return if range.start == start {
            Ok(Accepted { skip: 0, end: Some(range.end) })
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
        Ok(Accepted { skip: start, end: None })
    } else {
        Err(Failure::RangeIgnored { status })
    }
}

/// `Content-Range: bytes <start>-<end>/<total>` 的内容。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ContentRange {
    pub start: u64,
    /// 结束位置（含）。
    pub end: u64,
    /// 总大小；`*` 表示未知。
    pub total: Option<u64>,
}

fn content_range(headers: &HeaderMap) -> Option<ContentRange> {
    parse_content_range(headers.get(CONTENT_RANGE)?.to_str().ok()?)
}

pub(crate) fn parse_content_range(value: &str) -> Option<ContentRange> {
    let range = value.trim().strip_prefix("bytes")?.trim_start();
    let (span, total) = range.split_once('/')?;
    let (start, end) = span.split_once('-')?;
    let start = start.trim().parse().ok()?;
    let end = end.trim().parse().ok()?;
    if end < start {
        return None;
    }
    let total = match total.trim() {
        "*" => None,
        total => Some(total.parse().ok()?),
    };
    Some(ContentRange { start, end, total })
}

pub(crate) fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let value = headers.get(RETRY_AFTER)?.to_str().ok()?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::HeaderValue;

    fn headers(pairs: &[(reqwest::header::HeaderName, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(name.clone(), HeaderValue::from_str(value).unwrap());
        }
        map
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
    fn content_range_gives_start_end_and_total() {
        let range = |start, end, total| Some(ContentRange { start, end, total });
        assert_eq!(parse_content_range("bytes 100-199/1000"), range(100, 199, Some(1000)));
        assert_eq!(parse_content_range("bytes 0-0/*"), range(0, 0, None));
        assert_eq!(parse_content_range("bytes 5-4/10"), None);
        assert_eq!(parse_content_range("items 0-1/2"), None);
    }

    #[test]
    fn responses_for_a_different_file_size_are_rejected() {
        let changed = |r: Result<Accepted, Failure>| matches!(r, Err(Failure::Changed(_)));
        let ok = |skip, end| Accepted { skip, end };
        // 206：总大小对得上才用，起点不对按忽略范围处理；记下声明的结束位置。
        assert_eq!(
            check_body(206, Some("bytes 10-99/100"), Some(90), 10, 100, false).unwrap(),
            ok(0, Some(99))
        );
        assert_eq!(
            check_body(206, Some("bytes 10-49/100"), Some(40), 10, 100, false).unwrap(),
            ok(0, Some(49)),
            "只返回一部分时照样可用"
        );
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
        assert_eq!(check_body(200, None, Some(100), 10, 100, true).unwrap(), ok(10, None));
        // 大小未知时不核对。
        assert_eq!(check_body(200, None, None, 0, 0, false).unwrap(), ok(0, None));
    }

    #[test]
    fn precondition_failures_mean_the_file_changed() {
        assert!(matches!(check_error_status(412, None), Err(Failure::Changed(_))));
        assert!(matches!(check_error_status(416, None), Err(Failure::Changed(_))));
        assert!(matches!(check_error_status(404, None), Err(Failure::Http(404))));
        assert!(matches!(
            check_error_status(503, Some(Duration::from_secs(1))),
            Err(Failure::Throttled { status: 503, retry_after: Some(_) })
        ));
    }

    #[test]
    fn only_strong_validators_are_kept() {
        let strong = Validator::from_headers(&headers(&[
            (ETAG, "\"abc\""),
            (LAST_MODIFIED, "Wed, 21 Oct 2015 07:00:00 GMT"),
            (DATE, "Wed, 21 Oct 2015 07:28:00 GMT"),
        ]));
        assert_eq!(strong.etag.as_deref(), Some("\"abc\""));
        assert_eq!(strong.last_modified.as_deref(), Some("Wed, 21 Oct 2015 07:00:00 GMT"));

        let weak = Validator::from_headers(&headers(&[
            (ETAG, "W/\"abc\""),
            // 和响应时间只差 30 秒：可能同一秒内又被改过，不算强。
            (LAST_MODIFIED, "Wed, 21 Oct 2015 07:27:30 GMT"),
            (DATE, "Wed, 21 Oct 2015 07:28:00 GMT"),
        ]));
        assert!(!weak.is_some());
        // 没有 Date 时 Last-Modified 也不算强。
        let no_date =
            Validator::from_headers(&headers(&[(LAST_MODIFIED, "Wed, 21 Oct 2015 07:00:00 GMT")]));
        assert!(!no_date.is_some());
    }

    #[test]
    fn a_different_etag_means_the_file_changed() {
        let validator = Validator {
            etag: Some("\"v1\"".into()),
            last_modified: None,
        };
        assert!(validator.check(&headers(&[(ETAG, "\"v1\"")])).is_ok());
        assert!(validator.check(&HeaderMap::new()).is_ok(), "没给 ETag 时靠 If-Match");
        assert!(matches!(
            validator.check(&headers(&[(ETAG, "\"v2\"")])),
            Err(Failure::Changed(_))
        ));
    }

    #[test]
    fn a_different_last_modified_means_the_file_changed() {
        let validator = Validator {
            etag: None,
            last_modified: Some("Wed, 21 Oct 2015 07:00:00 GMT".into()),
        };
        assert!(
            validator
                .check(&headers(&[(LAST_MODIFIED, "Wed, 21 Oct 2015 07:00:00 GMT")]))
                .is_ok()
        );
        // 同一时刻的另一种写法（旧的 RFC 850 格式）不算变了。
        assert!(
            validator
                .check(&headers(&[(LAST_MODIFIED, "Wednesday, 21-Oct-15 07:00:00 GMT")]))
                .is_ok()
        );
        assert!(validator.check(&HeaderMap::new()).is_ok(), "没给 Last-Modified 时靠条件");
        assert!(matches!(
            validator.check(&headers(&[(LAST_MODIFIED, "Thu, 22 Oct 2015 07:00:00 GMT")])),
            Err(Failure::Changed(_))
        ));
        // ETag 一致、Last-Modified 变了，也算变了。
        let both = Validator {
            etag: Some("\"v1\"".into()),
            last_modified: Some("Wed, 21 Oct 2015 07:00:00 GMT".into()),
        };
        assert!(matches!(
            both.check(&headers(&[
                (ETAG, "\"v1\""),
                (LAST_MODIFIED, "Thu, 22 Oct 2015 07:00:00 GMT")
            ])),
            Err(Failure::Changed(_))
        ));
    }
}
