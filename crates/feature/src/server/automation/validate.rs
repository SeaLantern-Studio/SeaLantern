//! 检查任务内容。规则只在这里：编辑页通过 [`check_draft`] 查询所有问题来提示，
//! 保存时再用同一份规则把关（插件、旧界面、并发都可能绕过编辑页）。

use chrono::{DateTime, Utc};
use sealantern_contract::automation::{
    AutomationAction, AutomationEventKind, AutomationSettings, AutomationTaskDraft,
    AutomationTrigger, CompareOp, ConditionGroup, ConditionItem, DraftIssue, DraftVariables,
    EventMatcher, IssueField, LogPart, RunMessage, WhenRunning,
};

use super::condition_text;
use super::event::{compile_pattern, is_player_event, matcher_patterns, matcher_variable_names};
use super::expr::{self, LOOP_MAX_ROUNDS};
use super::regex_error::regex_problem;
use super::schedule::{INTERVAL_MAX_MINUTES, Schedule, every_minutes};
use super::task_file::{self, AutomationTaskEntry};
use super::task_store::FILE_MAX_BYTES;

/// 「单次任务时间已过」的问题代码：保存时单独报成 [`DraftProblem::OncePassed`]，
/// 检查文件时不算文件有误（只是不会再执行）。
pub const ONCE_PASSED: &str = "once_passed";

/// 「写出来的任务文件太大」的问题代码：只在软件里保存时拦；读文件时原文没超过上限就照常用。
pub const TASK_TOO_LARGE: &str = "task_too_large";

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

/// 检查任务内容，并把需要强制的值改好（名字去掉首尾空格，单次任务的总执行次数锁为 1）。
/// 规则和编辑页的查询（[`check_draft`]）是同一份。
pub fn normalize_draft(
    draft: &mut AutomationTaskDraft,
    now: DateTime<Utc>,
) -> Result<(), DraftProblem> {
    draft.name = draft.name.trim().to_owned();
    if let AutomationTrigger::Event(matcher) = &mut draft.trigger {
        clear_unused_options(matcher);
    }
    clear_listen_options(&mut draft.actions);
    if let AutomationTrigger::Schedule { cron_expression } = &draft.trigger
        && Schedule::parse(cron_expression).is_ok_and(|schedule| schedule.is_once())
    {
        draft.settings.max_runs = Some(1);
    }
    let Some(issue) = check_draft(draft, now).into_iter().next() else {
        return Ok(());
    };
    if issue.message.code == ONCE_PASSED {
        return Err(DraftProblem::OncePassed);
    }
    Err(invalid(format!(
        "{}: {:?} {}",
        issue.action_id.as_deref().unwrap_or("task"),
        issue.field,
        issue.message.code
    )))
}

/// 去掉这种事件用不上的选项：编辑页换了事件后，之前填的玩家、关键词、正则还留在数据里
/// （界面上已经隐藏），写进文件后读文件时会报「这个事件不能用这个选项」，任务就读不出来了。
fn clear_unused_options(matcher: &mut EventMatcher) {
    if !is_player_event(matcher.event) {
        matcher.players.clear();
    }
    if matcher.event != AutomationEventKind::PlayerChat {
        matcher.keyword.clear();
    }
    if matcher.event != AutomationEventKind::Custom {
        matcher.prefix_pattern.clear();
        matcher.body_pattern.clear();
    }
}

fn clear_listen_options(actions: &mut [AutomationAction]) {
    for action in actions {
        match action {
            AutomationAction::Listen { matcher, on_match, on_timeout, .. } => {
                clear_unused_options(matcher);
                clear_listen_options(on_match);
                clear_listen_options(on_timeout);
            }
            AutomationAction::If { on_true, on_false, .. } => {
                clear_listen_options(on_true);
                clear_listen_options(on_false);
            }
            AutomationAction::Loop { body, on_exit_unmet, .. } => {
                clear_listen_options(body);
                clear_listen_options(on_exit_unmet);
            }
            _ => {}
        }
    }
}

fn task_issue(field: IssueField, message: RunMessage) -> DraftIssue {
    DraftIssue { action_id: None, field, message }
}

/// 执行规则里的数值超出范围。`setting` 是设置项的名字，编辑页按它把问题显示在对应的输入框下面。
fn out_of_range(setting: &str, (min, max): (u32, u32)) -> RunMessage {
    RunMessage::new("out_of_range")
        .with("setting", setting)
        .with("min", min)
        .with("max", max)
}

/// 检查整个任务，收集所有问题（不在第一个问题就停）：任务本身的在前，每一步的在后。
/// 编辑页查询和保存时的检查共用这一份规则。
pub fn check_draft(draft: &AutomationTaskDraft, now: DateTime<Utc>) -> Vec<DraftIssue> {
    let mut issues = Vec::new();
    let name = draft.name.trim();
    if name.is_empty() {
        issues.push(task_issue(IssueField::Name, RunMessage::new("name_required")));
    } else if name.chars().count() > NAME_MAX_CHARS {
        issues.push(task_issue(
            IssueField::Name,
            RunMessage::new("name_too_long").with("max", NAME_MAX_CHARS),
        ));
    }
    if draft.actions.is_empty() {
        issues.push(task_issue(IssueField::Actions, RunMessage::new("actions_required")));
    }

    // 只查当前生效的设置：没生效的设置在编辑页上是隐藏的，查出问题用户也看不到、改不了。
    // 没生效的值保存时原样留着，重新打开开关时再查。
    let settings = &draft.settings;
    let mut ranges = vec![
        ("rate_limit_per_minute", settings.rate_limit_per_minute, RATE_LIMIT),
        ("max_depth", settings.max_depth, MAX_DEPTH),
        ("listen_max_seconds", settings.listen_max_seconds, LISTEN_MAX_SECONDS),
    ];
    if settings.when_running == WhenRunning::Queue {
        ranges.push(("queue_limit", settings.queue_limit, QUEUE_LIMIT));
    }
    if settings.catch_up && matches!(draft.trigger, AutomationTrigger::Schedule { .. }) {
        ranges.push(("catch_up_limit", settings.catch_up_limit, CATCH_UP_LIMIT));
    }
    if let Some(keep) = settings.keep_runs {
        ranges.push(("keep_runs", keep, KEEP_RUNS));
    }
    if let Some(max) = settings.max_runs {
        ranges.push(("max_runs", max, MAX_RUNS));
    }
    for (setting, value, (min, max)) in ranges {
        if !(min..=max).contains(&value) {
            issues.push(task_issue(IssueField::Settings, out_of_range(setting, (min, max))));
        }
    }

    match &draft.trigger {
        AutomationTrigger::Schedule { cron_expression } if cron_expression.trim().is_empty() => {
            issues.push(task_issue(IssueField::Schedule, RunMessage::new("schedule_required")));
        }
        AutomationTrigger::Schedule { cron_expression } => match Schedule::parse(cron_expression) {
            // 「每隔几分钟」超出范围：说清楚范围，不给解析器的原文
            Err(_) if every_minutes(cron_expression).is_some() => issues.push(task_issue(
                IssueField::Schedule,
                RunMessage::new("schedule_interval").with("max", INTERVAL_MAX_MINUTES),
            )),
            Err(error) => issues.push(task_issue(
                IssueField::Schedule,
                RunMessage::new("schedule_invalid").with("detail", error),
            )),
            Ok(schedule) => {
                // 单次执行写了不存在的日期（2 月 31 日）：说永远不会执行，不说时间已过
                let never_exists = schedule.is_once()
                    && schedule.next_after(DateTime::<Utc>::UNIX_EPOCH).is_none();
                if never_exists {
                    issues
                        .push(task_issue(IssueField::Schedule, RunMessage::new("schedule_never")));
                } else if schedule.once_passed(now) {
                    // 只在启用时算问题：停用的照样能保存，改好时间再启用
                    if draft.enabled {
                        issues.push(task_issue(IssueField::Schedule, RunMessage::new(ONCE_PASSED)));
                    }
                } else if schedule.next_after(now).is_none() {
                    // 例如 2 月 31 日、只限定了已经过去的年份：永远不会触发
                    issues
                        .push(task_issue(IssueField::Schedule, RunMessage::new("schedule_never")));
                }
            }
        },
        AutomationTrigger::Event(matcher) => {
            for (field, message) in matcher_problems(matcher) {
                issues.push(task_issue(field, message));
            }
        }
    }

    issues.extend(check_actions(&draft.actions, settings));

    // 写出来的任务文件太大的话，重新读时会当成文件有误（见 `task_store`）：保存前就拦下。
    // 这里还不知道任务 id，按最长的 id 算，估出来不会比真正写出来的小
    // （名字两头的空格、没生效的选项保存时才去掉，只会让真正写出来的更小）
    let longest_id = "x".repeat(task_file::ID_MAX_LEN);
    let size = task_file::write(
        &AutomationTaskEntry::from_draft(longest_id, draft.clone()),
        now.into(),
    )
    .len();
    if size as u64 > FILE_MAX_BYTES {
        issues.push(task_issue(
            IssueField::Actions,
            RunMessage::new(TASK_TOO_LARGE).with("max", FILE_MAX_BYTES / 1024),
        ));
    }
    issues
}

/// 循环体里没有会停下来等的步骤的循环（见 [`waits`]），编辑页提示「没有等待」用。
pub fn loops_without_wait(actions: &[AutomationAction]) -> Vec<String> {
    fn walk(actions: &[AutomationAction], out: &mut Vec<String>) {
        for action in actions {
            if let AutomationAction::Loop { id, body, .. } = action
                && !any_waits(body)
            {
                out.push(id.clone());
            }
            for branch in action.branches().into_iter().flatten() {
                walk(branch, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(actions, &mut out);
    out
}

/// 一组步骤（连同分支里的）有没有会停下来等的。
fn any_waits(actions: &[AutomationAction]) -> bool {
    actions.iter().any(|action| {
        waits(action)
            || action
                .branches()
                .is_some_and(|branches| branches.iter().any(|branch| any_waits(branch)))
    })
}

/// 正常情况下会花时间的步骤：等待、监听、等启动完成的启动 / 重启、停止服务器（要等它停下来）、
/// 重启（先停再启，停的那一半要等）、备份。服务器已经处在目标状态时这些也可能马上结束，
/// 但编辑时不知道执行时的状态，按正常情况算。发命令、桌面通知、设置变量、判断、记录、
/// 不等启动完成的启动都是一下就完的。
fn waits(action: &AutomationAction) -> bool {
    match action {
        AutomationAction::Wait { .. }
        | AutomationAction::Listen { .. }
        | AutomationAction::Stop { .. }
        | AutomationAction::Restart { .. }
        | AutomationAction::Backup { .. } => true,
        AutomationAction::Start { wait_ready, .. } => *wait_ready,
        _ => false,
    }
}

/// 编辑页上各处能用的变量（插入变量的按钮用），规则和执行时一致。
pub fn draft_variables(draft: &AutomationTaskDraft) -> DraftVariables {
    let trigger = match &draft.trigger {
        AutomationTrigger::Event(matcher) => matcher_variable_names(matcher),
        AutomationTrigger::Schedule { .. } => Vec::new(),
    };
    let mut variables = DraftVariables {
        trigger: trigger.clone(),
        ..DraftVariables::default()
    };
    collect_variables(&draft.actions, &trigger, &mut variables);
    variables
}

/// `available` 是这一层开头就能用的；这一层里每设置一个变量，后面的步骤就多一个。
fn collect_variables(actions: &[AutomationAction], available: &[String], out: &mut DraftVariables) {
    let mut here = available.to_vec();
    let with = |base: &[String], extra: &[String]| {
        let mut names = base.to_vec();
        for name in extra {
            if !names.contains(name) {
                names.push(name.clone());
            }
        }
        names
    };
    for action in actions {
        out.steps.insert(action.id().to_owned(), here.clone());
        match action {
            AutomationAction::Listen { matcher, on_match, on_timeout, .. } => {
                let names = matcher_variable_names(matcher);
                collect_variables(on_match, &with(&here, &names), out);
                collect_variables(on_timeout, &here, out);
                out.listens.insert(action.id().to_owned(), names);
            }
            AutomationAction::If { on_true, on_false, .. } => {
                collect_variables(on_true, &here, out);
                collect_variables(on_false, &here, out);
            }
            AutomationAction::Loop { variable, body, on_exit_unmet, .. } => {
                let variable = variable.trim();
                let inner = if variable.is_empty() {
                    here.clone()
                } else {
                    with(&here, &[variable.to_owned()])
                };
                collect_variables(body, &inner, out);
                collect_variables(on_exit_unmet, &here, out);
            }
            AutomationAction::SetVariable { name, .. } => {
                let name = name.trim();
                if !name.is_empty() {
                    here = with(&here, &[name.to_owned()]);
                }
            }
            _ => {}
        }
    }
}

/// 检查每一步，收集所有问题。
fn check_actions(actions: &[AutomationAction], settings: &AutomationSettings) -> Vec<DraftIssue> {
    let limits = Limits {
        max_depth: settings.max_depth,
        listen_max_seconds: settings.listen_max_seconds,
    };
    let mut issues = Vec::new();
    collect_issues(actions, &Place::default(), &limits, &mut issues);
    // 步骤 id 重复：问题按 id 对应到步骤，重复会指错地方
    let mut seen = std::collections::HashSet::new();
    let mut duplicates = Vec::new();
    collect_duplicate_ids(actions, &mut seen, &mut duplicates);
    for id in duplicates {
        issues.push(DraftIssue {
            action_id: Some(id),
            field: IssueField::Step,
            message: RunMessage::new("action_id_duplicate"),
        });
    }
    issues
}

fn collect_duplicate_ids<'a>(
    actions: &'a [AutomationAction],
    seen: &mut std::collections::HashSet<&'a str>,
    duplicates: &mut Vec<String>,
) {
    for action in actions {
        if !action.id().trim().is_empty() && !seen.insert(action.id()) {
            duplicates.push(action.id().to_owned());
        }
        for branch in action.branches().into_iter().flatten() {
            collect_duplicate_ids(branch, seen, duplicates);
        }
    }
}

struct Limits {
    max_depth: u32,
    listen_max_seconds: u32,
}

/// 动作所在的位置：嵌套了几层分支，外面有哪些循环（循环变量名，由外到内）。
#[derive(Clone, Default)]
struct Place<'a> {
    depth: u32,
    loops: Vec<&'a str>,
}

impl<'a> Place<'a> {
    /// 进入一个分支（监听、判断、循环都算一层）。
    fn branch(&self) -> Self {
        Self {
            depth: self.depth + 1,
            loops: self.loops.clone(),
        }
    }

    fn in_loop(&self, variable: &'a str) -> Self {
        let mut loops = self.loops.clone();
        loops.push(variable);
        Self { depth: self.depth, loops }
    }
}

/// 自定义规则的问题：前缀、正文两个正则至少填一个（都没填时两个输入框下面都提示），
/// 填了的要能编译。
fn matcher_problems(matcher: &EventMatcher) -> Vec<(IssueField, RunMessage)> {
    if matcher.event != AutomationEventKind::Custom {
        return Vec::new();
    }
    let field = |part| match part {
        LogPart::Prefix => IssueField::PrefixPattern,
        LogPart::Body => IssueField::BodyPattern,
    };
    let patterns = matcher_patterns(matcher);
    if patterns
        .iter()
        .all(|(_, pattern)| pattern.trim().is_empty())
    {
        return patterns
            .iter()
            .map(|(part, _)| (field(*part), RunMessage::new("pattern")))
            .collect();
    }
    patterns
        .iter()
        .filter_map(|(part, pattern)| {
            compile_pattern(pattern)
                .err()
                .map(|error| (field(*part), regex_problem(pattern, &error)))
        })
        .collect()
}

/// 条件组嵌套几层（最外层算 1）。
fn group_depth(group: &ConditionGroup) -> usize {
    1 + group
        .items
        .iter()
        .map(|item| match item {
            ConditionItem::Group(inner) => group_depth(inner),
            ConditionItem::Condition(_) => 0,
        })
        .max()
        .unwrap_or(0)
}

/// 找一个两边都是固定内容（没有变量、表达式）、至少一边不是数字、却用了大于小于的条件。
fn fixed_text_order(group: &ConditionGroup) -> Option<(String, String)> {
    group.items.iter().find_map(|item| match item {
        ConditionItem::Group(inner) => fixed_text_order(inner),
        ConditionItem::Condition(condition) => {
            let ordering = !matches!(condition.op, CompareOp::Eq | CompareOp::Ne);
            let fixed = |side: &str| !side.contains('{');
            let both_numbers = expr::parse_number(&condition.left).is_some()
                && expr::parse_number(&condition.right).is_some();
            (ordering && fixed(&condition.left) && fixed(&condition.right) && !both_numbers)
                .then(|| (condition.left.clone(), condition.right.clone()))
        }
    })
}

/// 一步的问题收集器。
struct Issues<'a> {
    action_id: &'a str,
    list: &'a mut Vec<DraftIssue>,
}

impl Issues<'_> {
    fn push(&mut self, field: IssueField, message: RunMessage) {
        self.list.push(DraftIssue {
            action_id: Some(self.action_id.to_owned()),
            field,
            message,
        });
    }

    fn range(&mut self, field: IssueField, value: u32, (min, max): (u32, u32)) {
        if !(min..=max).contains(&value) {
            self.push(
                field,
                RunMessage::new("out_of_range")
                    .with("min", min)
                    .with("max", max),
            );
        }
    }

    /// 文字里的表达式写法；有错只记第一个。
    fn texts<'t>(&mut self, field: IssueField, texts: impl IntoIterator<Item = &'t str>) {
        for text in texts {
            if let Err(error) = expr::check_syntax(text) {
                self.push(
                    field,
                    RunMessage::new("expression").with("expression", error.expression),
                );
                return;
            }
        }
    }

    /// 一组条件（含子组）：每个组都不能是空的；只记第一个问题。
    fn conditions(&mut self, group: &ConditionGroup) {
        fn walk<'g>(group: &'g ConditionGroup, empty: &mut bool, sides: &mut Vec<&'g str>) {
            *empty |= group.items.is_empty();
            for item in &group.items {
                match item {
                    ConditionItem::Condition(condition) => {
                        sides.extend([condition.left.as_str(), condition.right.as_str()]);
                    }
                    ConditionItem::Group(inner) => walk(inner, empty, sides),
                }
            }
        }
        if group_depth(group) > condition_text::MAX_NESTING {
            self.push(
                IssueField::Condition,
                RunMessage::new("too_deep").with("max", condition_text::MAX_NESTING),
            );
            return;
        }
        let (mut empty, mut sides) = (false, Vec::new());
        walk(group, &mut empty, &mut sides);
        if empty {
            self.push(IssueField::Condition, RunMessage::new("condition_required"));
            return;
        }
        if let Some((left, right)) = fixed_text_order(group) {
            // 两边都是写死的文字却比大小，执行时一定失败，保存时就拦下
            self.push(
                IssueField::Condition,
                RunMessage::new("text_order_compare")
                    .with("left", left)
                    .with("right", right),
            );
            return;
        }
        self.texts(IssueField::Condition, sides);
    }

    /// 设置变量、循环变量的名字：合法，且不能是外面循环的变量（循环变量不能改）。
    fn variable_name(&mut self, field: IssueField, name: &str, place: &Place) {
        let code = if name.trim().is_empty() {
            "variable_required"
        } else if !expr::is_identifier(name) {
            "variable_name"
        } else if place.loops.contains(&name) {
            "loop_variable_taken"
        } else {
            return;
        };
        self.push(field, RunMessage::new(code));
    }

    /// 带分支的动作：超过最大嵌套层数时记一个问题。
    fn nesting(&mut self, place: &Place, limits: &Limits) {
        if place.depth + 1 > limits.max_depth {
            self.push(IssueField::Step, RunMessage::new("nesting").with("max", limits.max_depth));
        }
    }
}

fn collect_issues<'a>(
    actions: &'a [AutomationAction],
    place: &Place<'a>,
    limits: &Limits,
    list: &mut Vec<DraftIssue>,
) {
    for action in actions {
        let mut issues = Issues { action_id: action.id(), list: &mut *list };
        if action.id().trim().is_empty() {
            issues.push(IssueField::Step, RunMessage::new("action_id"));
        }
        match action {
            AutomationAction::Command { text, .. } => {
                if text.trim().is_empty() {
                    issues.push(IssueField::Command, RunMessage::new("command"));
                } else {
                    // 执行时一行一条命令、逐行算表达式，所以逐行检查：跨行的 `{= }` 算写错
                    issues.texts(IssueField::Command, text.lines());
                }
            }
            AutomationAction::Wait { seconds, .. } => {
                issues.range(IssueField::Seconds, *seconds, WAIT_SECONDS);
            }
            // 不等待启动完成时超时不起作用，编辑页也不显示，不查
            AutomationAction::Start { wait_ready: true, timeout_seconds, .. }
            | AutomationAction::Restart { wait_ready: true, timeout_seconds, .. } => {
                issues.range(IssueField::Timeout, *timeout_seconds, START_TIMEOUT_SECONDS);
            }
            AutomationAction::Start { wait_ready: false, .. }
            | AutomationAction::Restart { wait_ready: false, .. } => {}
            AutomationAction::Stop { force_after_seconds, .. } => {
                if let Some(seconds) = force_after_seconds {
                    issues.range(IssueField::Timeout, *seconds, FORCE_AFTER_SECONDS);
                }
            }
            AutomationAction::Backup { contents, .. } => {
                if contents.is_empty() {
                    issues.push(IssueField::Contents, RunMessage::new("backup_contents"));
                }
            }
            AutomationAction::Notify { title, message, .. } => {
                if title.trim().is_empty() {
                    issues.push(IssueField::Title, RunMessage::new("title"));
                } else {
                    issues.texts(IssueField::Title, [title.as_str()]);
                }
                issues.texts(IssueField::Message, [message.as_str()]);
            }
            AutomationAction::Listen {
                matcher,
                timeout_seconds,
                on_match,
                on_timeout,
                ..
            } => {
                issues.nesting(place, limits);
                for (field, message) in matcher_problems(matcher) {
                    issues.push(field, message);
                }
                if *timeout_seconds == 0 || *timeout_seconds > limits.listen_max_seconds {
                    issues.push(
                        IssueField::Timeout,
                        RunMessage::new("listen_timeout").with("n", limits.listen_max_seconds),
                    );
                }
                let inner = place.branch();
                collect_issues(on_match, &inner, limits, list);
                collect_issues(on_timeout, &inner, limits, list);
            }
            AutomationAction::If { condition, on_true, on_false, .. } => {
                issues.nesting(place, limits);
                issues.conditions(condition);
                let inner = place.branch();
                collect_issues(on_true, &inner, limits, list);
                collect_issues(on_false, &inner, limits, list);
            }
            AutomationAction::Loop {
                times,
                variable,
                exit,
                body,
                on_exit_unmet,
                ..
            } => {
                issues.nesting(place, limits);
                if times.trim().is_empty() {
                    issues.push(IssueField::Times, RunMessage::new("loop_times_required"));
                } else if times.contains('{') {
                    // 带变量、表达式的只能执行时检查范围
                    issues.texts(IssueField::Times, [times.as_str()]);
                } else if expr::loop_rounds(times).is_none() {
                    issues.push(
                        IssueField::Times,
                        RunMessage::new("loop_times").with("max", LOOP_MAX_ROUNDS),
                    );
                }
                issues.variable_name(IssueField::Variable, variable, place);
                // 关掉退出条件时“跑满仍未满足”分支保留（编辑页灰显），执行时不会走到，照样检查
                if let Some(exit) = exit {
                    issues.conditions(&exit.condition);
                }
                let inner = place.branch();
                collect_issues(body, &inner.in_loop(variable), limits, list);
                // 跑满仍未满足退出条件时执行的分支不在这个循环里
                collect_issues(on_exit_unmet, &inner, limits, list);
            }
            AutomationAction::SetVariable { name, value, .. } => {
                issues.variable_name(IssueField::Name, name, place);
                issues.texts(IssueField::Value, [value.as_str()]);
            }
            AutomationAction::Break { .. } | AutomationAction::Continue { .. } => {
                if place.loops.is_empty() {
                    issues.push(IssueField::Step, RunMessage::new("break_outside_loop"));
                }
            }
            AutomationAction::RecordStart { .. }
            | AutomationAction::RecordStop { .. }
            | AutomationAction::End { .. } => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use sealantern_contract::automation::{
        AutomationSettings, CompareOp, Condition, ConditionJoin, ExitCheck, LoopExit, WhenUnmet,
    };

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
                prefix_pattern: String::new(),
                body_pattern: String::new(),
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
            prefix_pattern: String::new(),
            body_pattern: "(unclosed".into(),
        };
        let mut task = draft(AutomationTrigger::Event(matcher), vec![command("say hi")]);
        assert!(normalize_draft(&mut task, Utc::now()).is_err());
    }

    fn condition() -> ConditionGroup {
        ConditionGroup {
            join: ConditionJoin::All,
            items: vec![ConditionItem::Condition(Condition {
                left: "{i}".into(),
                op: CompareOp::Gt,
                right: "3".into(),
            })],
        }
    }

    #[test]
    fn loops_whose_rounds_never_wait_are_listed() {
        let start = |wait_ready| AutomationAction::Start {
            id: "st".into(),
            wait_ready,
            timeout_seconds: 60,
            when_unmet: WhenUnmet::Skip,
        };
        let stop = AutomationAction::Stop {
            id: "sp".into(),
            force_after_seconds: None,
            when_unmet: WhenUnmet::Skip,
        };
        let actions = vec![
            // 只有发命令：一口气跑完
            repeat("3", "a", vec![command("say")]),
            // 不等启动完成的启动不算等待
            repeat("3", "b", vec![start(false)]),
            // 等启动完成、停止服务器都算
            repeat("3", "c", vec![start(true)]),
            repeat("3", "d", vec![stop]),
            // 外层的等待在里层循环里：外层算有等待；里层自己只有命令，照样提示
            repeat(
                "3",
                "e",
                vec![
                    repeat("2", "f", vec![command("say")]),
                    AutomationAction::Wait { id: "w".into(), seconds: 1 },
                ],
            ),
        ];
        assert_eq!(loops_without_wait(&actions), vec!["loop-a", "loop-b", "loop-f"]);
    }

    fn repeat(times: &str, variable: &str, body: Vec<AutomationAction>) -> AutomationAction {
        AutomationAction::Loop {
            id: format!("loop-{variable}"),
            times: times.into(),
            variable: variable.into(),
            exit: None,
            body,
            on_exit_unmet: vec![],
        }
    }

    fn set(name: &str) -> AutomationAction {
        AutomationAction::SetVariable {
            id: "s".into(),
            name: name.into(),
            value: "1".into(),
        }
    }

    fn check(actions: Vec<AutomationAction>) -> Result<(), DraftProblem> {
        normalize_draft(&mut draft(daily(), actions), Utc::now())
    }

    #[test]
    fn expressions_are_checked_when_saving() {
        assert!(check(vec![command("say {= 2 * {n}}")]).is_ok());
        assert!(check(vec![command("say {= 2 *}")]).is_err());
        assert!(check(vec![command(r#"tellraw @a {"text":"{player}"}"#)]).is_ok());
    }

    #[test]
    fn loop_times_written_as_numbers_are_checked_when_saving() {
        assert!(check(vec![repeat("200", "i", vec![command("say {i}")])]).is_ok());
        assert!(check(vec![repeat("{= {n} * 2}", "i", vec![])]).is_ok());
        for bad in ["0", "201", "2.5", "abc", ""] {
            assert!(check(vec![repeat(bad, "i", vec![])]).is_err(), "{bad}");
        }
    }

    #[test]
    fn break_and_continue_must_be_inside_a_loop() {
        let brk = || AutomationAction::Break { id: "b".into() };
        assert!(check(vec![brk()]).is_err());
        assert!(check(vec![repeat("3", "i", vec![brk()])]).is_ok());
        // 放在循环里的判断分支中也可以
        let inside_if = AutomationAction::If {
            id: "if".into(),
            condition: condition(),
            on_true: vec![AutomationAction::Continue { id: "c".into() }],
            on_false: vec![],
        };
        assert!(check(vec![repeat("3", "i", vec![inside_if])]).is_ok());
        // “跑满仍未满足退出条件”分支不在这个循环里
        let outside = AutomationAction::Loop {
            id: "l".into(),
            times: "3".into(),
            variable: "i".into(),
            exit: Some(LoopExit {
                check: ExitCheck::BeforeRound,
                condition: condition(),
            }),
            body: vec![],
            on_exit_unmet: vec![brk()],
        };
        assert!(check(vec![outside]).is_err());
    }

    #[test]
    fn variable_names_follow_the_rules() {
        assert!(check(vec![set("total_2")]).is_ok());
        assert!(check(vec![set("2total")]).is_err());
        assert!(check(vec![set("a-b")]).is_err());
        // 循环变量不能改，内外两层循环不能同名
        assert!(check(vec![repeat("3", "i", vec![set("i")])]).is_err());
        assert!(check(vec![repeat("3", "i", vec![repeat("3", "i", vec![])])]).is_err());
        assert!(check(vec![repeat("3", "i", vec![repeat("3", "j", vec![set("sum")])])]).is_ok());
    }

    #[test]
    fn exit_branch_without_exit_condition_is_kept_and_still_checked() {
        let looped = |inner| AutomationAction::Loop {
            id: "l".into(),
            times: "3".into(),
            variable: "i".into(),
            exit: None,
            body: vec![],
            on_exit_unmet: vec![inner],
        };
        assert!(check(vec![looped(command("say x"))]).is_ok());
        assert!(check(vec![looped(command(""))]).is_err());
    }

    #[test]
    fn all_branching_actions_count_towards_max_depth() {
        let nested = repeat(
            "2",
            "i",
            vec![AutomationAction::If {
                id: "if".into(),
                condition: condition(),
                on_true: vec![listen(1)],
                on_false: vec![],
            }],
        );
        assert!(check(vec![nested.clone()]).is_ok());
        assert!(check(vec![repeat("2", "k", vec![nested])]).is_err());
    }

    #[test]
    fn problems_that_would_only_show_up_at_run_time_are_caught_when_saving() {
        let now = Utc::now();
        let codes = |draft: &AutomationTaskDraft| -> Vec<String> {
            check_draft(draft, now)
                .into_iter()
                .map(|issue| issue.message.code)
                .collect()
        };
        // 2 月 31 日永远不会到
        let never = draft(
            AutomationTrigger::Schedule { cron_expression: "0 0 4 31 2 *".into() },
            vec![command("say hi")],
        );
        assert_eq!(codes(&never), vec!["schedule_never"]);
        // 单次执行写了不存在的日期：同样是永远不会到，不是时间已过
        let never_once = draft(
            AutomationTrigger::Schedule {
                cron_expression: "0 0 4 31 2 * 2027".into(),
            },
            vec![command("say hi")],
        );
        assert_eq!(codes(&never_once), vec!["schedule_never"]);
        // 步骤 id 重复
        let duplicated = draft(daily(), vec![command("say a"), command("say b")]);
        assert_eq!(codes(&duplicated), vec!["action_id_duplicate"]);
        // 两边都是固定文字却比大小；有变量、两边都是数字的不算
        let compare = |left: &str, right: &str| {
            draft(
                daily(),
                vec![AutomationAction::If {
                    id: "c".into(),
                    condition: ConditionGroup {
                        join: ConditionJoin::All,
                        items: vec![ConditionItem::Condition(Condition {
                            left: left.into(),
                            op: CompareOp::Gt,
                            right: right.into(),
                        })],
                    },
                    on_true: vec![],
                    on_false: vec![],
                }],
            )
        };
        assert_eq!(codes(&compare("Steve", "1")), vec!["text_order_compare"]);
        assert!(codes(&compare("{n}", "1")).is_empty());
        assert!(codes(&compare("2", "1.5")).is_empty());
    }

    #[test]
    fn check_actions_lists_every_problem_with_its_step_and_field() {
        let actions = vec![
            AutomationAction::Command {
                id: "c".into(),
                text: " ".into(),
                when_unmet: WhenUnmet::Skip,
            },
            AutomationAction::Notify {
                id: "n".into(),
                title: "{= 1 +}".into(),
                message: "ok {= 2 *}".into(),
            },
            repeat("0", "2i", vec![AutomationAction::Break { id: "b".into() }]),
            AutomationAction::Continue { id: "outside".into() },
            set("x"),
        ];
        let found: Vec<_> = check_actions(&actions, &AutomationSettings::default())
            .into_iter()
            .map(|issue| {
                (
                    issue.action_id.unwrap_or_default(),
                    issue.field,
                    issue.message.code,
                    issue.message.params,
                )
            })
            .collect();
        let expression = |text: &str| {
            std::collections::BTreeMap::from([("expression".to_owned(), text.to_owned())])
        };
        assert_eq!(
            found,
            vec![
                ("c".into(), IssueField::Command, "command".into(), Default::default()),
                ("n".into(), IssueField::Title, "expression".into(), expression("{= 1 +}")),
                ("n".into(), IssueField::Message, "expression".into(), expression("{= 2 *}")),
                (
                    "loop-2i".into(),
                    IssueField::Times,
                    "loop_times".into(),
                    std::collections::BTreeMap::from([("max".to_owned(), "200".to_owned())])
                ),
                (
                    "loop-2i".into(),
                    IssueField::Variable,
                    "variable_name".into(),
                    Default::default()
                ),
                (
                    "outside".into(),
                    IssueField::Step,
                    "break_outside_loop".into(),
                    Default::default()
                ),
            ]
        );
    }

    #[test]
    fn empty_condition_groups_are_problems_at_any_depth() {
        let with_group = |inner: Vec<ConditionItem>| AutomationAction::If {
            id: "if".into(),
            condition: ConditionGroup {
                join: ConditionJoin::All,
                items: vec![
                    condition().items.remove(0),
                    ConditionItem::Group(ConditionGroup { join: ConditionJoin::Any, items: inner }),
                ],
            },
            on_true: vec![],
            on_false: vec![],
        };
        let codes = |action| {
            check_actions(&[action], &AutomationSettings::default())
                .into_iter()
                .map(|issue| (issue.field, issue.message.code))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            codes(with_group(vec![])),
            vec![(IssueField::Condition, "condition_required".to_owned())]
        );
        assert!(codes(with_group(condition().items)).is_empty());
    }

    #[test]
    fn options_the_event_cannot_use_are_dropped_when_saving() {
        let leftover = |event| EventMatcher {
            event,
            players: vec!["Steve".into()],
            keyword: "hi".into(),
            prefix_pattern: "p".into(),
            body_pattern: "b".into(),
        };
        let mut listen_step = listen(1);
        if let AutomationAction::Listen { matcher, .. } = &mut listen_step {
            *matcher = leftover(AutomationEventKind::ServerCrashed);
        }
        let mut task = draft(
            AutomationTrigger::Event(leftover(AutomationEventKind::PlayerJoin)),
            vec![repeat("2", "i", vec![listen_step])],
        );
        normalize_draft(&mut task, Utc::now()).unwrap();
        let AutomationTrigger::Event(trigger) = &task.trigger else {
            unreachable!()
        };
        assert_eq!(
            (trigger.players.len(), trigger.keyword.as_str(), trigger.body_pattern.as_str()),
            (1, "", "")
        );
        let AutomationAction::Loop { body, .. } = &task.actions[0] else {
            unreachable!()
        };
        let AutomationAction::Listen { matcher, .. } = &body[0] else {
            unreachable!()
        };
        assert!(matcher.players.is_empty() && matcher.keyword.is_empty());
        assert!(matcher.prefix_pattern.is_empty() && matcher.body_pattern.is_empty());
    }

    #[test]
    fn variables_follow_the_same_scopes_as_running() {
        let custom = EventMatcher {
            event: AutomationEventKind::Custom,
            players: vec![],
            keyword: String::new(),
            prefix_pattern: String::new(),
            // 转义的 `\(?<x>` 不是分组
            body_pattern: r"^(?<who>\w+) paid (?P<amount>\d+) \(?<x>".into(),
        };
        let set = |id: &str, name: &str| AutomationAction::SetVariable {
            id: id.into(),
            name: name.into(),
            value: "1".into(),
        };
        let after_set = AutomationAction::Wait { id: "after".into(), seconds: 1 };
        let mut looped = repeat("2", "round", vec![set("inner", "n"), after_set]);
        if let AutomationAction::Loop { on_exit_unmet, .. } = &mut looped {
            on_exit_unmet.push(AutomationAction::Wait { id: "unmet".into(), seconds: 1 });
        }
        let mut listened = listen(1);
        if let AutomationAction::Listen { on_timeout, .. } = &mut listened {
            on_timeout.push(AutomationAction::Wait { id: "late".into(), seconds: 1 });
        }
        let task = draft(
            AutomationTrigger::Event(custom),
            vec![set("a", "total"), looped, listened, command("say end")],
        );
        let variables = draft_variables(&task);
        assert_eq!(variables.trigger, vec!["who", "amount"]);
        let at = |id: &str| variables.steps[id].join(",");
        assert_eq!(at("a"), "who,amount");
        // 循环体里多一个轮次变量，里面设置的只在里面后面的步骤能用
        assert_eq!(at("inner"), "who,amount,total,round");
        assert_eq!(at("after"), "who,amount,total,round,n");
        assert_eq!(at("unmet"), "who,amount,total");
        // 监听：等到了的分支多出事件的变量，超时分支没有
        assert_eq!(at("late"), "who,amount,total");
        assert_eq!(variables.listens["l1"], vec!["player"]);
    }

    #[test]
    fn interval_out_of_range_says_the_range() {
        let task = draft(
            AutomationTrigger::Schedule { cron_expression: "@every 1441m".into() },
            vec![command("say hi")],
        );
        let issues = check_draft(&task, Utc::now());
        assert_eq!(issues[0].message.code, "schedule_interval");
        assert_eq!(issues[0].message.params["max"], "1440");
    }

    #[test]
    fn tasks_whose_file_would_be_too_large_are_rejected() {
        let too_large = |task: &AutomationTaskDraft| {
            check_draft(task, Utc::now())
                .iter()
                .any(|issue| issue.message.code == TASK_TOO_LARGE)
        };
        let small = draft(daily(), vec![command("say hi")]);
        assert!(!too_large(&small));
        // 读文件时超过 1 MiB 就当成文件有误：写出来会超过的不让保存
        let big = draft(daily(), vec![command(&"x".repeat(FILE_MAX_BYTES as usize + 1))]);
        assert!(too_large(&big));
    }

    #[test]
    fn settings_that_are_not_in_effect_are_not_checked() {
        let codes = |draft: AutomationTaskDraft| -> Vec<(IssueField, String)> {
            check_draft(&draft, Utc::now())
                .into_iter()
                .map(|issue| (issue.field, issue.message.code))
                .collect()
        };
        let start = |wait_ready| AutomationAction::Start {
            id: "s".into(),
            wait_ready,
            timeout_seconds: 0,
            when_unmet: WhenUnmet::Fail,
        };
        let mut task = draft(
            AutomationTrigger::Schedule { cron_expression: "0 0 3 * * *".into() },
            vec![start(false)],
        );
        task.settings.when_running = WhenRunning::Skip;
        task.settings.queue_limit = 0;
        task.settings.catch_up = false;
        task.settings.catch_up_limit = 0;
        assert!(codes(task.clone()).is_empty());

        task.settings.when_running = WhenRunning::Queue;
        task.settings.catch_up = true;
        task.actions = vec![start(true)];
        assert_eq!(
            codes(task.clone()),
            vec![
                (IssueField::Settings, "out_of_range".to_owned()),
                (IssueField::Settings, "out_of_range".to_owned()),
                (IssueField::Timeout, "out_of_range".to_owned()),
            ]
        );

        // 补跑只对定时触发有用
        task.trigger = AutomationTrigger::Event(EventMatcher {
            event: AutomationEventKind::PlayerJoin,
            players: vec![],
            keyword: String::new(),
            prefix_pattern: String::new(),
            body_pattern: String::new(),
        });
        task.settings.when_running = WhenRunning::Skip;
        task.actions = vec![start(false)];
        assert!(codes(task).is_empty());
    }

    #[test]
    fn task_level_problems_come_first_and_name_no_step() {
        let mut task =
            draft(AutomationTrigger::Schedule { cron_expression: "not a schedule".into() }, vec![]);
        task.name = "   ".into();
        task.settings.when_running = WhenRunning::Queue;
        task.settings.queue_limit = 0;
        let found: Vec<_> = check_draft(&task, Utc::now())
            .into_iter()
            .map(|issue| (issue.action_id, issue.field, issue.message.code))
            .collect();
        assert_eq!(
            found,
            vec![
                (None, IssueField::Name, "name_required".to_owned()),
                (None, IssueField::Actions, "actions_required".to_owned()),
                (None, IssueField::Settings, "out_of_range".to_owned()),
                (None, IssueField::Schedule, "schedule_invalid".to_owned()),
            ]
        );

        // 自定义规则的触发方式：空的规则
        let matcher = EventMatcher {
            event: AutomationEventKind::Custom,
            players: vec![],
            keyword: String::new(),
            prefix_pattern: String::new(),
            body_pattern: " ".into(),
        };
        let task = draft(AutomationTrigger::Event(matcher), vec![command("say")]);
        let found: Vec<_> = check_draft(&task, Utc::now())
            .into_iter()
            .map(|issue| (issue.action_id, issue.field, issue.message.code))
            .collect();
        assert_eq!(
            found,
            vec![
                (None, IssueField::PrefixPattern, "pattern".to_owned()),
                (None, IssueField::BodyPattern, "pattern".to_owned()),
            ]
        );
    }
}
