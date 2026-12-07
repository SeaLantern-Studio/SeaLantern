//! 检查提交的任务内容。前端会做同样的检查并给出提示，这里是最后一道关，
//! 不能只靠前端（插件、旧界面、并发都可能绕过）。

use chrono::{DateTime, Utc};
use regex::Regex;
use sealantern_contract::automation::{
    AutomationAction, AutomationEventKind, AutomationTaskDraft, AutomationTrigger, EventMatcher,
};

use super::schedule::Schedule;

/// 和编辑器输入框的范围一致。
const NAME_MAX_CHARS: usize = 100;
const QUEUE_LIMIT: (u32, u32) = (1, 100);
const RATE_LIMIT: (u32, u32) = (1, 600);
const MAX_RUNS: (u32, u32) = (1, 100_000);
const CATCH_UP_LIMIT: (u32, u32) = (1, 50);
const MAX_DEPTH: (u32, u32) = (1, 10);
const LISTEN_MAX_SECONDS: (u32, u32) = (1, 86_400);
const KEEP_RUNS: (u32, u32) = (1, 100_000);
const WAIT_SECONDS: (u32, u32) = (1, 86_400);
const START_TIMEOUT_SECONDS: (u32, u32) = (10, 3_600);
const FORCE_AFTER_SECONDS: (u32, u32) = (10, 3_600);

/// 检查不通过的原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DraftProblem {
    /// 内容不合法（附说明，只写进日志）。
    Invalid(String),
    /// 启用了时间已过的单次任务。
    OncePassed,
}

fn invalid(message: impl Into<String>) -> DraftProblem {
    DraftProblem::Invalid(message.into())
}

fn in_range(name: &str, value: u32, (min, max): (u32, u32)) -> Result<(), DraftProblem> {
    if (min..=max).contains(&value) {
        Ok(())
    } else {
        Err(invalid(format!("{name} must be within {min}..={max}, got {value}")))
    }
}

/// 检查任务内容，并把需要强制的值改好（单次任务的总执行次数锁为 1）。
pub fn normalize_draft(
    draft: &mut AutomationTaskDraft,
    now: DateTime<Utc>,
) -> Result<(), DraftProblem> {
    draft.name = draft.name.trim().to_owned();
    if draft.name.is_empty() {
        return Err(invalid("name must not be empty"));
    }
    if draft.name.chars().count() > NAME_MAX_CHARS {
        return Err(invalid("name is too long"));
    }
    if draft.actions.is_empty() {
        return Err(invalid("actions must not be empty"));
    }

    let settings = &mut draft.settings;
    in_range("queue_limit", settings.queue_limit, QUEUE_LIMIT)?;
    in_range("rate_limit_per_minute", settings.rate_limit_per_minute, RATE_LIMIT)?;
    in_range("catch_up_limit", settings.catch_up_limit, CATCH_UP_LIMIT)?;
    in_range("max_depth", settings.max_depth, MAX_DEPTH)?;
    in_range("listen_max_seconds", settings.listen_max_seconds, LISTEN_MAX_SECONDS)?;
    if let Some(keep) = settings.keep_runs {
        in_range("keep_runs", keep, KEEP_RUNS)?;
    }
    if let Some(max) = settings.max_runs {
        in_range("max_runs", max, MAX_RUNS)?;
    }

    match &draft.trigger {
        AutomationTrigger::Schedule { cron_expression } => {
            let schedule =
                Schedule::parse(cron_expression).map_err(|error| invalid(error.to_string()))?;
            if schedule.is_once() {
                settings.max_runs = Some(1);
                if draft.enabled && schedule.next_after(now).is_none() {
                    return Err(DraftProblem::OncePassed);
                }
            }
        }
        AutomationTrigger::Event(matcher) => validate_matcher(matcher)?,
    }

    let limits = Limits {
        max_depth: draft.settings.max_depth,
        listen_max_seconds: draft.settings.listen_max_seconds,
    };
    validate_actions(&draft.actions, 0, &limits)
}

struct Limits {
    max_depth: u32,
    listen_max_seconds: u32,
}

fn validate_matcher(matcher: &EventMatcher) -> Result<(), DraftProblem> {
    if matcher.event == AutomationEventKind::Custom {
        if matcher.pattern.trim().is_empty() {
            return Err(invalid("custom event needs a pattern"));
        }
        Regex::new(&matcher.pattern).map_err(|error| invalid(format!("bad pattern: {error}")))?;
    }
    Ok(())
}

fn validate_actions(
    actions: &[AutomationAction],
    depth: u32,
    limits: &Limits,
) -> Result<(), DraftProblem> {
    for action in actions {
        if action.id().trim().is_empty() {
            return Err(invalid("action id must not be empty"));
        }
        match action {
            AutomationAction::Command { text, .. } => {
                if text.trim().is_empty() {
                    return Err(invalid("command must not be empty"));
                }
            }
            AutomationAction::Wait { seconds, .. } => {
                in_range("wait seconds", *seconds, WAIT_SECONDS)?
            }
            AutomationAction::Start { timeout_seconds, .. }
            | AutomationAction::Restart { timeout_seconds, .. } => {
                in_range("start timeout", *timeout_seconds, START_TIMEOUT_SECONDS)?;
            }
            AutomationAction::Stop { force_after_seconds, .. } => {
                if let Some(seconds) = force_after_seconds {
                    in_range("force_after_seconds", *seconds, FORCE_AFTER_SECONDS)?;
                }
            }
            AutomationAction::Backup { contents, .. } => {
                if contents.is_empty() {
                    return Err(invalid("backup needs at least one content"));
                }
            }
            AutomationAction::Notify { title, .. } => {
                if title.trim().is_empty() {
                    return Err(invalid("notify title must not be empty"));
                }
            }
            AutomationAction::Listen {
                matcher,
                timeout_seconds,
                on_match,
                on_timeout,
                ..
            } => {
                if depth + 1 > limits.max_depth {
                    return Err(invalid("listen nesting is deeper than max_depth"));
                }
                validate_matcher(matcher)?;
                if *timeout_seconds == 0 || *timeout_seconds > limits.listen_max_seconds {
                    return Err(invalid("listen timeout exceeds listen_max_seconds"));
                }
                validate_actions(on_match, depth + 1, limits)?;
                validate_actions(on_timeout, depth + 1, limits)?;
            }
            AutomationAction::RecordStart { .. }
            | AutomationAction::RecordStop { .. }
            | AutomationAction::End { .. } => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use sealantern_contract::automation::{AutomationSettings, WhenUnmet};

    use super::*;

    fn draft(trigger: AutomationTrigger, actions: Vec<AutomationAction>) -> AutomationTaskDraft {
        AutomationTaskDraft {
            server_id: "s1".into(),
            name: "  任务  ".into(),
            icon: None,
            icon_color: None,
            enabled: true,
            trigger,
            actions,
            settings: AutomationSettings::default(),
        }
    }

    fn command(text: &str) -> AutomationAction {
        AutomationAction::Command {
            id: "a1".into(),
            text: text.into(),
            when_unmet: WhenUnmet::Skip,
        }
    }

    fn daily() -> AutomationTrigger {
        AutomationTrigger::Schedule { cron_expression: "0 0 4 * * *".into() }
    }

    fn listen(depth: u32) -> AutomationAction {
        let inner = if depth > 1 {
            vec![listen(depth - 1)]
        } else {
            vec![command("say hi")]
        };
        AutomationAction::Listen {
            id: format!("l{depth}"),
            matcher: EventMatcher {
                event: AutomationEventKind::PlayerJoin,
                players: vec![],
                keyword: String::new(),
                pattern: String::new(),
            },
            timeout_seconds: 60,
            on_match: inner,
            on_timeout: vec![],
        }
    }

    #[test]
    fn trims_the_name_and_accepts_a_normal_task() {
        let mut task = draft(daily(), vec![command("say hi")]);
        normalize_draft(&mut task, Utc::now()).unwrap();
        assert_eq!(task.name, "任务");
    }

    #[test]
    fn rejects_empty_commands_and_missing_actions() {
        let mut task = draft(daily(), vec![command("  ")]);
        assert!(matches!(normalize_draft(&mut task, Utc::now()), Err(DraftProblem::Invalid(_))));
        let mut task = draft(daily(), vec![]);
        assert!(matches!(normalize_draft(&mut task, Utc::now()), Err(DraftProblem::Invalid(_))));
    }

    #[test]
    fn once_tasks_lock_max_runs_and_cannot_be_enabled_in_the_past() {
        let past = AutomationTrigger::Schedule {
            cron_expression: "0 0 4 1 1 * 2020".into(),
        };
        let mut task = draft(past.clone(), vec![command("say hi")]);
        assert_eq!(normalize_draft(&mut task, Utc::now()), Err(DraftProblem::OncePassed));

        let mut task = draft(past, vec![command("say hi")]);
        task.enabled = false;
        task.settings.max_runs = Some(5);
        normalize_draft(&mut task, Utc::now()).unwrap();
        assert_eq!(task.settings.max_runs, Some(1));
    }

    #[test]
    fn listen_nesting_is_limited_by_max_depth() {
        let mut task = draft(daily(), vec![listen(3)]);
        normalize_draft(&mut task, Utc::now()).unwrap();
        let mut task = draft(daily(), vec![listen(4)]);
        assert!(normalize_draft(&mut task, Utc::now()).is_err());
    }

    #[test]
    fn custom_patterns_must_compile() {
        let matcher = EventMatcher {
            event: AutomationEventKind::Custom,
            players: vec![],
            keyword: String::new(),
            pattern: "(unclosed".into(),
        };
        let mut task = draft(AutomationTrigger::Event(matcher), vec![command("say hi")]);
        assert!(normalize_draft(&mut task, Utc::now()).is_err());
    }
}
