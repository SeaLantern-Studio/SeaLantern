//! 正则写错时的说明：常见的几种按错误种类给出代码和出错的位置（第几个字符），界面按代码
//! 翻成界面语言；其余的保留正则引擎的英文原文。
//!
//! 正则引擎（`regex`）报错只给一段带 `^` 标记的英文；这里用它底下的语法解析器
//! （`regex-syntax`）再解析一遍，拿到错误种类和位置。

use regex_syntax::ast::{ErrorKind, parse::Parser};
use sealantern_contract::automation::RunMessage;

/// 正则写错的说明：常见的是 `regex_<种类>`（参数 `at`：第几个字符，从 1 起），其余是
/// `pattern_invalid`（参数 `detail`：正则引擎的英文原文）。
pub fn regex_problem(pattern: &str, error: &regex::Error) -> RunMessage {
    if let Err(ast) = Parser::new().parse(pattern)
        && let Some(kind) = common_kind(ast.kind())
    {
        // 位置按字符数，不按字节（中文一个字算一个）
        let at = pattern[..ast.span().start.offset].chars().count() + 1;
        return RunMessage::new(format!("regex_{kind}")).with("at", at);
    }
    RunMessage::new("pattern_invalid").with("detail", error.to_string())
}

/// 常见的几种（用户 12-17 定的 10 种），其余为空。
fn common_kind(kind: &ErrorKind) -> Option<&'static str> {
    Some(match kind {
        ErrorKind::GroupUnclosed => "group_unclosed",
        ErrorKind::GroupUnopened => "group_unopened",
        ErrorKind::ClassUnclosed => "class_unclosed",
        ErrorKind::RepetitionMissing => "repetition_missing",
        ErrorKind::RepetitionCountInvalid
        | ErrorKind::RepetitionCountUnclosed
        | ErrorKind::RepetitionCountDecimalEmpty => "repetition_count",
        ErrorKind::EscapeUnrecognized => "escape_unknown",
        ErrorKind::EscapeUnexpectedEof => "escape_at_end",
        ErrorKind::ClassRangeInvalid => "range_reversed",
        ErrorKind::UnsupportedLookAround => "lookaround",
        ErrorKind::UnsupportedBackreference => "backreference",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn problem(pattern: &str) -> (String, Option<String>) {
        let error = regex::Regex::new(pattern).unwrap_err();
        let message = regex_problem(pattern, &error);
        (message.code.clone(), message.params.get("at").cloned())
    }

    #[test]
    fn common_mistakes_get_a_code_and_a_position() {
        let at = |n: usize| Some(n.to_string());
        assert_eq!(problem("(abc"), ("regex_group_unclosed".into(), at(1)));
        assert_eq!(problem("abc)"), ("regex_group_unopened".into(), at(4)));
        assert_eq!(problem("[abc"), ("regex_class_unclosed".into(), at(1)));
        assert_eq!(problem("*abc"), ("regex_repetition_missing".into(), at(1)));
        assert_eq!(problem("a{3,1}").0, "regex_repetition_count");
        assert_eq!(problem("a{3").0, "regex_repetition_count");
        assert_eq!(problem(r"\q"), ("regex_escape_unknown".into(), at(1)));
        assert_eq!(problem("abc\\").0, "regex_escape_at_end");
        assert_eq!(problem("[z-a]").0, "regex_range_reversed");
        assert_eq!(problem("a(?=b)").0, "regex_lookaround");
        assert_eq!(problem(r"(a)\1").0, "regex_backreference");
        // 位置按字符数：中文一个字算一个
        assert_eq!(problem("签到(abc"), ("regex_group_unclosed".into(), at(3)));
    }

    #[test]
    fn other_mistakes_keep_the_engine_text() {
        let pattern = r"\p{NoSuchClass}";
        let error = regex::Regex::new(pattern).unwrap_err();
        let message = regex_problem(pattern, &error);
        assert_eq!(message.code, "pattern_invalid");
        assert!(message.params["detail"].contains("Unicode"));
    }
}
