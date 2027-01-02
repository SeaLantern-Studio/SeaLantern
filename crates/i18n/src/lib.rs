//! 后端自己要显示的文字的多语言：托盘菜单、文件选择框、控制台里的「服务器启动中」、
//! 自动任务的提醒（系统通知和页面提示的标题、正文）和控制台说明行。
//!
//! 前端界面的文字在 `src/language/*.json`，这里只放后端拼的文字。失败原因（`msg_*`）、
//! 事件名、备份内容名前后端各有一份，改的时候两边一起改。
//!
//! - 语言文件是 `locales/<语言>.yml`，语言和前端支持的一样；参数写成 `%{name}`。
//! - 每次取文字都传入语言，不用全局的当前语言：语言来自软件设置，并行测试也不会互相影响。
//! - 当前语言没有的文字用英文，英文也没有时返回键名。

use std::borrow::Cow;

rust_i18n::i18n!("locales", fallback = "en-US");

/// 支持的语言（和前端一样）。
pub const LOCALES: &[&str] = &[
    "zh-CN", "zh-TW", "en-US", "de-DE", "es-ES", "fr-FA", "ja-JP", "ko-KR", "ru-RU", "vi-VN",
];

/// 取文字，`%{name}` 换成 `params` 里的值。
pub fn t(locale: &str, key: &str, params: &[(&str, &str)]) -> String {
    match lookup(locale, key) {
        Some(template) => fill(&template, params),
        None => key.to_owned(),
    }
}

/// 有没有这段文字（当前语言或英文里）。
pub fn has(locale: &str, key: &str) -> bool {
    lookup(locale, key).is_some()
}

fn lookup(locale: &str, key: &str) -> Option<String> {
    _rust_i18n_try_translate(locale, key).map(Cow::into_owned)
}

/// 一次扫描替换参数：参数值里恰好有 `%{…}`（比如玩家在聊天里打的）不会再被替换。
fn fill(template: &str, params: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("%{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        match after.find('}') {
            Some(end) => {
                let name = &after[..end];
                match params.iter().find(|(key, _)| *key == name) {
                    Some((_, value)) => out.push_str(value),
                    None => out.push_str(&rest[start..start + 2 + end + 1]),
                }
                rest = &after[end + 1..];
            }
            None => {
                out.push_str(&rest[start..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::*;

    /// 语言文件里的键和每段文字的参数名。
    fn entries(locale: &str) -> BTreeMap<String, BTreeSet<String>> {
        let path = format!("{}/locales/{locale}.yml", env!("CARGO_MANIFEST_DIR"));
        let text = std::fs::read_to_string(&path).unwrap();
        let mut out = BTreeMap::new();
        for line in text.lines().skip(1) {
            let (key, value) = line.split_once(": ").unwrap();
            let key: String = serde_like_unquote(key);
            let value: String = serde_like_unquote(value);
            let params = value
                .split("%{")
                .skip(1)
                .filter_map(|part| part.split_once('}').map(|(name, _)| name.to_owned()))
                .collect();
            out.insert(key, params);
        }
        out
    }

    fn serde_like_unquote(text: &str) -> String {
        text.trim()
            .strip_prefix('"')
            .and_then(|text| text.strip_suffix('"'))
            .unwrap_or(text)
            .replace("\\\"", "\"")
    }

    #[test]
    fn every_language_has_the_same_keys_and_parameters() {
        let english = entries("en-US");
        for locale in LOCALES {
            assert_eq!(entries(locale), english, "{locale}");
        }
    }

    #[test]
    fn texts_follow_the_language_and_fall_back_to_english() {
        assert_eq!(t("zh-CN", "tray.quit", &[]), "退出");
        assert_eq!(t("en-US", "tray.quit", &[]), "Quit");
        assert_eq!(t("xx-YY", "tray.quit", &[]), "Quit");
        assert_eq!(t("zh-CN", "no.such.key", &[]), "no.such.key");
        assert!(has("ja-JP", "automation.notice_failed_title"));
    }

    #[test]
    fn parameters_are_filled_once() {
        assert_eq!(
            t("zh-CN", "automation.note_command", &[("command", "say %{command}")]),
            "发送命令：say %{command}"
        );
        assert_eq!(fill("%{a}-%{missing}-%{", &[("a", "1")]), "1-%{missing}-%{");
    }
}
