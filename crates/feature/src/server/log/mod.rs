//! 服务器日志数据库的存储、读取与批量写入。
//!
//! 控制台日志存在实例数据库（[`crate::server::database`]）里：`store` 提供日志表
//! 和增量读取，`writer` 提供高频输出场景下的批量写入。本模块不绑定任何宿主。

mod line;
mod store;
mod writer;

pub use line::{console_line, generic_body, strip_ansi};
pub use store::{LogLine, read_filtered_logs, read_logs};
pub(crate) use store::{MIGRATION, SOURCE_MIGRATION};
pub use writer::LogWriter;

/// 日志来源：这一行是谁写的。命名约定见 `docs/design/console-log.md`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogSource {
    /// Sea Lantern 自身写入的说明性日志。
    SeaLantern,
    /// 用户在软件的控制台里输入的命令。
    User,
    /// 自动任务执行过程的说明。
    Automation,
    /// 服务器进程输出（stdout / stderr）。
    Server,
}

impl LogSource {
    /// 数据库中的来源标识。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SeaLantern => "sealantern",
            Self::User => "sealantern::user",
            Self::Automation => "sealantern::automation",
            Self::Server => "server",
        }
    }
}
