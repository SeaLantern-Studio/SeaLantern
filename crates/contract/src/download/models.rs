//! 下载任务契约模型。
//!
//! 定义宿主消费的下载任务信息模型，全部可序列化，供跨传输面传递。

/// 下载任务状态（对齐前端 `TaskStatus` 形状）。
///
/// 手写序列化以匹配前端期望：unit 变体输出为字符串
/// （`"Pending"`/`"Downloading"`/`"Completed"`），错误变体输出为
/// `{ "Error": "..." }` 对象。
#[derive(Debug, Clone, PartialEq)]
pub enum DownloadTaskStatus {
    /// 排队中（尚未开始）。
    Pending,
    /// 下载中。
    Downloading,
    /// 已完成。
    Completed,
    /// 失败（携带错误信息）。
    Error(String),
}

impl serde::Serialize for DownloadTaskStatus {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeMap;
        match self {
            Self::Pending => serializer.serialize_str("Pending"),
            Self::Downloading => serializer.serialize_str("Downloading"),
            Self::Completed => serializer.serialize_str("Completed"),
            Self::Error(message) => {
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("Error", message)?;
                map.end()
            }
        }
    }
}

/// 下载任务信息（宿主消费的契约模型，对齐前端 `DownloadTaskInfo`）。
///
/// `rename_all = "snake_case"` 显式声明契约字段命名：序列化输出
/// `total_size` / `is_finished` 等 snake_case 字段名，与其余契约模型
/// 保持一致（前端 `src/api/downloader.ts` 同步消费 snake_case 形状）。
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub struct DownloadTaskInfo {
    /// 任务标识。
    pub id: String,
    /// 文件总大小（字节）。
    pub total_size: u64,
    /// 已下载字节数。
    pub downloaded: u64,
    /// 进度百分比（0.0 - 100.0）。
    pub progress: f64,
    /// 任务状态。
    pub status: DownloadTaskStatus,
    /// 是否已结束（完成、出错或取消）。
    pub is_finished: bool,
    /// 实际保存路径；创建时冲突参数为“改名”时可能和请求的路径不同。
    pub save_path: String,
    /// 发起方标识（创建任务时传入的固定标识）。
    pub origin: String,
    /// 失败类别；未失败时为 `None`。宿主据此生成面向用户的文案，
    /// `DownloadTaskStatus::Error` 中的文本只用于诊断。
    pub error_code: Option<DownloadFailureCode>,
    /// 与失败相关的 HTTP 状态码（如有）。
    pub http_status: Option<u16>,
    /// 每一段已下载的部分，按起点排序，用于分段显示进度；完成后各段都
    /// `done` 且首尾相接。文件大小未知时为空。
    pub segments: Vec<DownloadSegment>,
}

/// 一段已下载的部分 `[start, end)`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub struct DownloadSegment {
    /// 这一段的起点（含），创建后不变，可用作这一段的标识。
    pub start: u64,
    /// 已写到的位置（不含）。
    pub end: u64,
    /// 这一段已经写完。
    pub done: bool,
    /// 正有连接在写入这一段。
    pub active: bool,
}

/// 下载失败的类别（序列化为 snake_case 字符串，如 `"rate_limited"`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadFailureCode {
    /// 服务器限流或暂时不可用，重试后仍然失败。
    RateLimited,
    /// 服务器上找不到该文件。
    NotFound,
    /// 服务器拒绝访问。
    AccessDenied,
    /// 服务器返回了其他错误状态码。
    ServerError,
    /// 服务器不支持断点续传，下载无法完成。
    RangeUnsupported,
    /// 下载期间服务器上的文件发生了变化，重新下载后仍不一致。
    FileChanged,
    /// 网络连接失败或中断，重试后仍然失败。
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

/// 创建下载任务时，目标路径冲突的处理方式。
///
/// 冲突有两种：路径正被一个进行中的任务占着；磁盘上已有同名文件。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadConflictPolicy {
    /// 有冲突就不建任务、不动文件，把冲突种类返回给调用方。
    Ask,
    /// 换一个没被占用的名字（如 `server (1).jar`），实际路径随任务信息返回。
    Rename,
    /// 换掉磁盘上已有的文件；路径被进行中的任务占着时仍返回冲突。
    Overwrite,
    /// 换掉磁盘上已有的文件；路径被进行中的任务占着时取消它，等它收尾完再开始。
    Replace,
}

/// 目标路径冲突的种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadConflict {
    /// 路径正被一个进行中（或等待中）的下载任务占着。
    InUse,
    /// 磁盘上已有同名文件。
    FileExists,
}

/// 创建下载任务的输入；Tauri 命令和 HTTP 接口直接收这个类型（字段 snake_case）。
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct DownloadRequest {
    /// 下载 URL。
    pub url: String,
    /// 本地保存路径。
    pub save_path: String,
    /// 这个任务同时使用的连接数上限；为 `None` 时用设置里的单任务连接数。
    pub thread_count: Option<usize>,
    /// 目标路径冲突时的处理方式。
    pub on_conflict: DownloadConflictPolicy,
    /// 发起方标识：小写字母、数字和 `_`、`.`、`-`，如 `create_server_view`。
    pub origin: String,
    /// 文件的 sha256（十六进制）；给出时下载完校验，磁盘上已有一致的文件时不再下载。
    pub sha256: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_status_serializes_as_frontend_shape() {
        // unit 变体输出为字符串（前端期望 "Pending"/"Downloading"/"Completed"）。
        assert_eq!(serde_json::to_string(&DownloadTaskStatus::Pending).unwrap(), "\"Pending\"");
        assert_eq!(
            serde_json::to_string(&DownloadTaskStatus::Downloading).unwrap(),
            "\"Downloading\""
        );
        assert_eq!(serde_json::to_string(&DownloadTaskStatus::Completed).unwrap(), "\"Completed\"");
        // 错误变体输出为 { "Error": "..." } 对象（前端 errorMessage 判定 "Error" in status）。
        assert_eq!(
            serde_json::to_string(&DownloadTaskStatus::Error("boom".into())).unwrap(),
            r#"{"Error":"boom"}"#
        );
    }

    #[test]
    fn task_info_serializes_snake_case_fields() {
        // 契约统一使用 snake_case（total_size/is_finished），与其余模型一致。
        let info = DownloadTaskInfo {
            id: "abc".into(),
            total_size: 100,
            downloaded: 60,
            progress: 60.0,
            status: DownloadTaskStatus::Downloading,
            is_finished: false,
            save_path: "/tmp/a.jar".into(),
            origin: "download_view.file".into(),
            error_code: None,
            http_status: None,
            segments: vec![DownloadSegment {
                start: 0,
                end: 60,
                done: false,
                active: true,
            }],
        };
        let json = serde_json::to_string(&info).unwrap();
        assert!(json.contains("\"total_size\":100"), "missing total_size: {json}");
        assert!(json.contains("\"is_finished\":false"), "missing is_finished: {json}");
        assert!(
            json.contains(r#""segments":[{"start":0,"end":60,"done":false,"active":true}]"#),
            "segments shape: {json}"
        );
        assert!(json.contains(r#""save_path":"/tmp/a.jar""#), "save_path: {json}");
        assert!(json.contains(r#""origin":"download_view.file""#), "origin: {json}");
        assert!(!json.contains("totalSize"), "camelCase leaked: {json}");
        assert!(!json.contains("isFinished"), "camelCase leaked: {json}");
    }

    #[test]
    fn failure_code_serializes_as_snake_case_string() {
        assert_eq!(
            serde_json::to_string(&DownloadFailureCode::RateLimited).unwrap(),
            "\"rate_limited\""
        );
        assert_eq!(
            serde_json::to_string(&DownloadFailureCode::RangeUnsupported).unwrap(),
            "\"range_unsupported\""
        );
        assert_eq!(
            serde_json::to_string(&DownloadFailureCode::ChecksumMismatch).unwrap(),
            "\"checksum_mismatch\""
        );
    }

    #[test]
    fn conflict_values_use_snake_case() {
        assert_eq!(serde_json::to_string(&DownloadConflict::InUse).unwrap(), "\"in_use\"");
        assert_eq!(
            serde_json::to_string(&DownloadConflict::FileExists).unwrap(),
            "\"file_exists\""
        );
        let policy: DownloadConflictPolicy = serde_json::from_str("\"replace\"").unwrap();
        assert_eq!(policy, DownloadConflictPolicy::Replace);
    }

    #[test]
    fn request_parses_from_the_frontend_shape() {
        // 可选字段省略时当作没给。
        let request: DownloadRequest = serde_json::from_str(
            r#"{"url":"https://example.com/a.jar","save_path":"/tmp/a.jar","on_conflict":"ask","origin":"download_view.file"}"#,
        )
        .unwrap();
        assert_eq!(request.thread_count, None);
        assert_eq!(request.sha256, None);
        assert_eq!(request.on_conflict, DownloadConflictPolicy::Ask);

        let request: DownloadRequest = serde_json::from_str(
            r#"{"url":"https://example.com/a.jar","save_path":"/tmp/a.jar","thread_count":4,"on_conflict":"rename","origin":"update","sha256":"ab"}"#,
        )
        .unwrap();
        assert_eq!(request.thread_count, Some(4));
        assert_eq!(request.sha256.as_deref(), Some("ab"));

        // 冲突参数和发起方必填。
        assert!(
            serde_json::from_str::<DownloadRequest>(
                r#"{"url":"https://example.com/a.jar","save_path":"/tmp/a.jar","origin":"x"}"#
            )
            .is_err()
        );
    }
}
