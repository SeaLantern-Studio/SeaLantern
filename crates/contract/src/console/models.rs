//! 服务器控制台日志契约模型。
//!
//! 定义宿主消费的控制台日志行，全部可序列化，供跨传输面传递。

/// 日志级别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsoleLogLevel {
    Error,
    Warning,
    Success,
    Info,
    Notice,
    Debug,
    /// 没有标级别，比如报错后面的堆栈、用户输入的命令。
    None,
}

/// 日志筛选条件：同一项里满足任意一个即可，不同项要同时满足；空的项不限制。
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct ConsoleLogFilter {
    pub levels: Vec<ConsoleLogLevel>,
    /// 来源标识，要完全一致。
    pub sources: Vec<String>,
    /// 从这一刻起（Unix 秒，含）。
    pub from: Option<i64>,
    /// 到这一刻为止（Unix 秒，不含）。
    pub to: Option<i64>,
}

/// 服务器控制台日志行（宿主消费的契约模型）。
///
/// `sequence` 为单调递增的行号游标，宿主可将其作为增量读取的
/// `since` 参数继续拉取后续日志。
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub struct ConsoleLogLine {
    /// 行号（单调递增游标，用于增量读取）。
    pub sequence: i64,
    /// 写入时刻（Unix 秒）。
    pub timestamp: i64,
    /// 日志来源标识，取值见 `docs/design/console-log.md`。
    pub source: String,
    /// 日志行文本。
    pub line: String,
    /// 日志级别。
    pub level: ConsoleLogLevel,
    /// 行首标出级别的那个方括号（去掉颜色码，如 `[12:00:00 INFO]`），界面据此上色。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level_tag: Option<String>,
}
