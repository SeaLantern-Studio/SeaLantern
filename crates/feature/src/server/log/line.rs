//! 日志行的通用处理：去掉颜色码、粗略去掉行首前缀。

use std::sync::LazyLock;

use regex::Regex;

static ANSI: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]").expect("ansi pattern"));
/// 不依赖格式识别的粗略前缀：开头连续的 `[...]` 和随后的冒号。
static GENERIC_PREFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\[[^\]]*\]\s*(\[[^\]]*\]\s*)*:?\s*").expect("prefix pattern"));

/// 去掉颜色码和行尾空白。
pub fn strip_ansi(line: &str) -> String {
    ANSI.replace_all(line, "").trim_end().to_owned()
}

/// 不依赖格式识别、粗略去掉前缀后的正文。只用于不会触发任务的判断（如游戏内 `/stop`）。
pub fn generic_body(line: &str) -> String {
    GENERIC_PREFIX.replace(&strip_ansi(line), "").into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generic_body_only_strips_bracket_prefixes() {
        assert_eq!(generic_body("\x1b[0m[1 INFO]: Stopping the server"), "Stopping the server");
        assert_eq!(
            generic_body("[1 INFO]: <Steve> Stopping the server"),
            "<Steve> Stopping the server"
        );
    }
}
