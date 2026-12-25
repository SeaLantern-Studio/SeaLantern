//! 日志行的通用处理：去掉颜色码、粗略去掉行首前缀、识别级别。

use std::sync::LazyLock;

use regex::Regex;
use sealantern_contract::console::{ConsoleLogLevel, ConsoleLogLine};

use super::LogSource;

static ANSI: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]").expect("ansi pattern"));
/// 不依赖格式识别的粗略前缀：开头连续的 `[...]` 和随后的冒号。
static GENERIC_PREFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\[[^\]]*\]\s*(\[[^\]]*\]\s*)*:?\s*").expect("prefix pattern"));

static LEVEL_WORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?-u:\b)(?:(?<error>ERROR|SEVERE|FATAL|CRITICAL|EMERG|ALERT)|(?<warning>WARN|WARNING)|(?<success>SUCCESS)|(?<info>INFO)|(?<notice>NOTICE)|(?<debug>DEBUG|TRACE|VERBOSE))(?-u:\b)",
    )
    .expect("level pattern")
});

/// 去掉颜色码和行尾空白。
pub fn strip_ansi(line: &str) -> String {
    ANSI.replace_all(line, "").trim_end().to_owned()
}

/// 不依赖格式识别、粗略去掉前缀后的正文。只用于不会触发任务的判断（如游戏内 `/stop`）。
pub fn generic_body(line: &str) -> String {
    GENERIC_PREFIX.replace(&strip_ansi(line), "").into_owned()
}

/// 组成给宿主的日志行，顺便识别级别。
pub fn console_line(sequence: i64, timestamp: i64, source: String, line: String) -> ConsoleLogLine {
    let (level, level_tag) = detect_level(&source, &line);
    ConsoleLogLine {
        sequence,
        timestamp,
        source,
        line,
        level,
        level_tag,
    }
}

/// 识别一行的级别，以及标出级别的那个方括号。
///
/// 只看行首连续的 `[...]`，正文里的字样不算；行首没有方括号的行（如 Java 自己打印的
/// `WARNING: ...`）才看全文。用户输入的命令没有级别。
pub(super) fn detect_level(source: &str, line: &str) -> (ConsoleLogLevel, Option<String>) {
    if source == LogSource::User.as_str() {
        return (ConsoleLogLevel::None, None);
    }
    let text = strip_ansi(line);
    let mut rest = text.trim_start();
    let mut tagged = false;
    while let Some(end) = rest.strip_prefix('[').and_then(|inner| inner.find(']')) {
        let tag = &rest[..end + 2];
        if let Some(level) = level_word(tag) {
            return (level, Some(tag.to_owned()));
        }
        tagged = true;
        rest = rest[end + 2..].trim_start();
    }
    let level = if tagged {
        ConsoleLogLevel::None
    } else if text.contains("ERROR") || text.contains("[STDERR]") {
        ConsoleLogLevel::Error
    } else if text.contains("WARNING") || text.contains("[WARN]") {
        ConsoleLogLevel::Warning
    } else {
        ConsoleLogLevel::None
    };
    (level, None)
}

fn level_word(tag: &str) -> Option<ConsoleLogLevel> {
    let word = LEVEL_WORD.captures(tag)?;
    [
        ("error", ConsoleLogLevel::Error),
        ("warning", ConsoleLogLevel::Warning),
        ("success", ConsoleLogLevel::Success),
        ("info", ConsoleLogLevel::Info),
        ("notice", ConsoleLogLevel::Notice),
        ("debug", ConsoleLogLevel::Debug),
    ]
    .into_iter()
    .find_map(|(name, level)| word.name(name).map(|_| level))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_comes_from_the_leading_brackets() {
        use ConsoleLogLevel::{Debug, Error, Info, None as Unmarked, Warning};
        for (line, level, tag) in [
            ("\x1b[m\x1b[0m[08:50:59 INFO] [Minecraft]: ERROR", Info, Some("[08:50:59 INFO]")),
            ("[12:00:00] [Server thread/WARN]: Behind", Warning, Some("[Server thread/WARN]")),
            ("[Sea Lantern] [ERROR] 启动失败", Error, Some("[ERROR]")),
            ("[main/TRACE]: x", Debug, Some("[main/TRACE]")),
            ("[12:00:00] [Information]: [ERROR] in body", Unmarked, None),
            ("WARNING: old java", Warning, None),
            ("java ERROR here", Error, None),
            ("\tat a.b.C.d(C.java:1)", Unmarked, None),
            ("[unclosed INFO", Unmarked, None),
        ] {
            let expected = (level, tag.map(str::to_owned));
            assert_eq!(detect_level("server", line), expected, "{line}");
        }
        assert_eq!(detect_level("sealantern::user", "say [ERROR]"), (Unmarked, None));
    }

    #[test]
    fn generic_body_only_strips_bracket_prefixes() {
        assert_eq!(generic_body("\x1b[0m[1 INFO]: Stopping the server"), "Stopping the server");
        assert_eq!(
            generic_body("[1 INFO]: <Steve> Stopping the server"),
            "<Steve> Stopping the server"
        );
    }
}
