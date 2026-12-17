//! 自动任务提醒的文字（系统通知和页面提示共用）。
//!
//! 提醒可能在页面不在时发出（轻量模式下窗口已销毁），所以由宿主按软件语言拼好，
//! 页面直接显示。文字在 `crates/i18n/locales/`；失败原因（`msg_*`）前端也有一份
//! （执行详情用），改的时候两边一起改。

use sealantern_contract::automation::{AutomationNotice, RunError, RunTriggerKind, SkippedTrigger};

/// 某种语言的文案。
pub struct Texts {
    locale: String,
}

impl Texts {
    pub fn new(language: &str) -> Self {
        Self { locale: language.to_owned() }
    }

    /// 取文案并填参数（`%{name}`）；当前语言没有时用英文，都没有时返回键名。
    pub fn t(&self, key: &str, params: &[(&str, &str)]) -> String {
        sealantern_i18n::t(&self.locale, key, params)
    }

    /// 后端给的说明代码翻成文字；没有译文时直接用代码。
    fn message(&self, code: &str, params: &[(&str, &str)]) -> String {
        let key = format!("automation.msg_{code}");
        if sealantern_i18n::has(&self.locale, &key) {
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
        let Some(step) = error.step else {
            return reason;
        };
        let step = self.t("automation.step_n", &[("n", &step.to_string())]);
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
                .join(&self.t("common.clause_separator", &[])),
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

    fn failed(step: Option<u32>) -> AutomationNotice {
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
        let (title, body) = texts.notice(&failed(Some(2)), "生存服");
        assert_eq!(title, "自动任务执行失败");
        assert!(body.starts_with("生存服 上的「每日备份」执行失败，第 2 步："), "{body}");
        assert!(!body.contains("{{"), "{body}");

        let (_, body) = texts.notice(&failed(None), "生存服");
        assert!(!body.contains("步"), "{body}");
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
                    planned_at: None,
                },
            },
            system: true,
        };
        let (title, body) = Texts::new("zh-CN").notice(&notice, "生存服");
        assert_eq!(title, "自动任务未执行");
        assert_eq!(body, "生存服 上的「欢迎」因上一次还在执行而跳过（Steve）");
    }

    #[test]
    fn every_language_has_its_own_text() {
        let (title, body) = Texts::new("ja-JP").notice(&failed(Some(1)), "s");
        assert_ne!(title, Texts::new("en-US").t("automation.notice_failed_title", &[]));
        assert!(!body.contains("%{"), "{body}");
        let (title, _) = Texts::new("xx-YY").notice(&failed(None), "s");
        assert_eq!(title, Texts::new("en-US").t("automation.notice_failed_title", &[]));
    }
}
