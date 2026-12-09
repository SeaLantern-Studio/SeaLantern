//! 自动任务系统通知的文字。
//!
//! 系统通知可能在页面不在时发出（轻量模式下窗口已销毁），所以由这里拼文字，
//! 直接读前端的语言文件，写法和前端页面提示一致。页面提示的文字在
//! `src/components/views/automation/automationNotice.ts` 的 `noticeText`，
//! 改这里的文字时那边要一起改，反过来也一样。
//! 自动任务的文案只有简体中文和英文，其他语言和前端一样回退到英文。

use std::sync::LazyLock;

use sealantern_contract::automation::{
    AutomationNotice, ListenBranch, RunError, RunTriggerKind, SkippedTrigger, StepPathPart,
};
use serde_json::Value;

const FALLBACK: &str = "en-US";

static LOCALES: LazyLock<Vec<(&'static str, Value)>> = LazyLock::new(|| {
    [
        ("zh-CN", include_str!("../../../src/language/zh-CN.json")),
        ("en-US", include_str!("../../../src/language/en-US.json")),
    ]
    .into_iter()
    .map(|(code, raw)| {
        let value = serde_json::from_str(raw).unwrap_or_else(|error| {
            tracing::error!(code, %error, "failed to parse locale file");
            Value::Null
        });
        (code, value)
    })
    .collect()
});

/// 某种语言的文案。
pub struct Texts {
    locale: &'static str,
}

impl Texts {
    pub fn new(language: &str) -> Self {
        let locale = LOCALES
            .iter()
            .map(|(code, _)| *code)
            .find(|code| *code == language)
            .unwrap_or(FALLBACK);
        Self { locale }
    }

    fn lookup(&self, key: &str, locale: &str) -> Option<String> {
        let (_, root) = LOCALES.iter().find(|(code, _)| *code == locale)?;
        key.split('.')
            .try_fold(&root["sealantern"], |node, part| node.get(part))?
            .as_str()
            .map(str::to_owned)
    }

    fn has(&self, key: &str) -> bool {
        self.lookup(key, self.locale)
            .or_else(|| self.lookup(key, FALLBACK))
            .is_some()
    }

    /// 取文案并填参数（`{{name}}`）；当前语言没有时用英文，都没有时返回键名。
    pub fn t(&self, key: &str, params: &[(&str, &str)]) -> String {
        let template = self
            .lookup(key, self.locale)
            .or_else(|| self.lookup(key, FALLBACK))
            .unwrap_or_else(|| key.to_owned());
        params
            .iter()
            .fold(template, |text, (name, value)| text.replace(&format!("{{{{{name}}}}}"), value))
    }

    /// 后端给的说明代码翻成文字；没有译文时直接用代码。
    fn message(&self, code: &str, params: &[(&str, &str)]) -> String {
        let key = format!("automation.msg_{code}");
        if self.has(&key) {
            self.t(&key, params)
        } else {
            code.to_owned()
        }
    }

    /// 失败原因，带上是第几步。
    fn error(&self, error: &RunError) -> String {
        let params: Vec<(&str, &str)> = error
            .message
            .params
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        let reason = self.message(&error.message.code, &params);
        let Some(step) = error.step.as_ref().filter(|step| !step.is_empty()) else {
            return reason;
        };
        let step = match step.as_slice() {
            [StepPathPart::Index(n)] => self.t("automation.step_n", &[("n", &n.to_string())]),
            parts => parts
                .iter()
                .map(|part| match part {
                    StepPathPart::Index(n) => n.to_string(),
                    StepPathPart::Branch(ListenBranch::OnMatch) => {
                        self.t("automation.branch_match", &[])
                    }
                    StepPathPart::Branch(ListenBranch::OnTimeout) => {
                        self.t("automation.branch_timeout", &[])
                    }
                })
                .collect::<Vec<_>>()
                .join(" → "),
        };
        self.t("automation.error_at_step", &[("step", &step), ("reason", &reason)])
    }

    /// 没执行的那次是什么触发的。
    fn skipped_trigger(&self, skip: &SkippedTrigger) -> String {
        match skip.trigger.kind {
            RunTriggerKind::Manual => self.t("automation.detail_manual", &[]),
            RunTriggerKind::Schedule => self.t("automation.skip_trigger_schedule", &[]),
            RunTriggerKind::Event => skip
                .trigger
                .variables
                .values()
                .cloned()
                .collect::<Vec<_>>()
                .join("，"),
        }
    }

    /// 提醒的标题和正文：标题说明发生了什么，正文写哪个服务器上的哪个任务、因为什么；
    /// “桌面通知”动作用它自己的标题和正文。
    pub fn notice(&self, notice: &AutomationNotice, server: &str) -> (String, String) {
        match notice {
            AutomationNotice::Failed { task_name, error, .. } => (
                self.t("automation.notice_failed_title", &[]),
                self.t(
                    "automation.notice_failed_body",
                    &[("server", server), ("task", task_name), ("reason", &self.error(error))],
                ),
            ),
            AutomationNotice::Skipped { task_name, skip, .. } => {
                let reason = serde_json::to_value(skip.reason)
                    .ok()
                    .and_then(|value| value.as_str().map(str::to_owned))
                    .unwrap_or_default();
                let trigger = self.skipped_trigger(skip);
                let trigger = if trigger.is_empty() {
                    String::new()
                } else {
                    self.t("automation.notice_skip_trigger", &[("trigger", &trigger)])
                };
                (
                    self.t("automation.notice_skipped_title", &[]),
                    self.t(
                        "automation.notice_skipped_body",
                        &[
                            ("server", server),
                            ("task", task_name),
                            ("reason", &self.t(&format!("automation.notice_skip_{reason}"), &[])),
                            ("trigger", &trigger),
                        ],
                    ),
                )
            }
            // 用户自己写的标题和正文，原样显示
            AutomationNotice::Message { title, body, .. } => (title.clone(), body.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use chrono::Utc;
    use sealantern_contract::automation::{RunMessage, RunTrigger, SkipReason};

    use super::*;

    fn failed(step: Option<Vec<StepPathPart>>) -> AutomationNotice {
        AutomationNotice::Failed {
            server_id: "s1".into(),
            task_id: "t1".into(),
            task_name: "每日备份".into(),
            run_id: "r1".into(),
            error: RunError {
                step,
                message: RunMessage::new("server_not_running"),
            },
            system: true,
        }
    }

    #[test]
    fn failure_text_matches_the_page_notice() {
        let texts = Texts::new("zh-CN");
        let (title, body) = texts.notice(&failed(Some(vec![StepPathPart::Index(2)])), "生存服");
        assert_eq!(title, "自动任务执行失败");
        assert!(body.starts_with("生存服 上的「每日备份」执行失败，第 2 步："), "{body}");
        assert!(!body.contains("{{"), "{body}");

        let nested = texts.notice(
            &failed(Some(vec![
                StepPathPart::Index(3),
                StepPathPart::Branch(ListenBranch::OnTimeout),
                StepPathPart::Index(1),
            ])),
            "生存服",
        );
        assert!(nested.1.contains("3 → 超时 → 1："), "{}", nested.1);
    }

    #[test]
    fn skipped_text_names_the_trigger() {
        let notice = AutomationNotice::Skipped {
            server_id: "s1".into(),
            task_id: "t1".into(),
            task_name: "欢迎".into(),
            skip: SkippedTrigger {
                id: "k1".into(),
                task_id: "t1".into(),
                task_name: "欢迎".into(),
                task_deleted: false,
                at: Utc::now(),
                reason: SkipReason::Running,
                limit: None,
                trigger: RunTrigger {
                    kind: RunTriggerKind::Event,
                    event: None,
                    variables: BTreeMap::from([("player".into(), "Steve".into())]),
                    scheduled_at: None,
                },
            },
            system: true,
        };
        let (title, body) = Texts::new("zh-CN").notice(&notice, "生存服");
        assert_eq!(title, "自动任务未执行");
        assert_eq!(body, "生存服 上的「欢迎」因上一次还在执行而跳过（Steve）");
    }

    #[test]
    fn other_languages_fall_back_to_english() {
        let (title, _) = Texts::new("ja-JP").notice(&failed(None), "s");
        assert_eq!(title, Texts::new("en-US").t("automation.notice_failed_title", &[]));
        assert_ne!(title, "automation.notice_failed_title");
    }
}
