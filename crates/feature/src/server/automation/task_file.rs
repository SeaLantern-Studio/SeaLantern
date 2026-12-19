//! 任务文件：一个自动任务一个 YAML 文件（实例目录 `.sealantern/automation/tasks/*.yaml`），
//! 和跨任务的设置文件 `.sealantern/automation/settings.yaml`。
//!
//! 文件格式是专门设计的，不照搬软件内部的结构，读写时转换：
//!
//! - 步骤类型当键名，主参数写在类型键的值上，其他选项和它并列（`- wait: 5s`、
//!   `- stop:` 下面并列 `force_after: 30s`）；没有参数的步骤只写名字（`- start`）。
//!   每个选项的值类型是固定的，和它属于哪种步骤无关，所以读到就能按类型解析、报出准确的行列。
//! - 和默认值一样的选项不写。默认值是格式的一部分，改了要升 [`FORMAT_VERSION`]。
//! - 判断、退出条件写成一行表达式（条件弹窗「表达式」模式的写法）。
//! - 步骤 id 不写进文件，读入时按位置生成（`3`、`3.then.1`），同一份文件每次读出来一样。
//! - 时间带单位（`30s`、`5m`、`1h30m`），不带单位的数字算错。
//! - 不带 `/` 的名字都是软件自己的；`插件ID/名字`（和插件步骤上的简写 `/名字`）留给插件，
//!   现在还不支持插件，读到就报「需要插件」。只加新东西（默认值等于原来行为的新选项、
//!   新步骤）不升版本；旧版软件读到不认识的会按「文件有误」处理、不改文件。
//! - 不支持 YAML 锚点（`&名字`、`*名字`）、合并键（`<<`）和一个文件多个文档。
//! - 读时接受 BOM 和 Windows 换行；写时一律不带 BOM、`\n` 换行。

use std::fmt;

use chrono::{DateTime, FixedOffset};
use sealantern_contract::automation::{
    AutomationAction, AutomationEventKind, AutomationSettings, AutomationTaskDraft,
    AutomationTrigger, BackupWhenRunning, ConditionGroup, EventMatcher, ExitCheck, FailureNotice,
    LoopExit, RunMessage, SkipNotice, WhenRunning, WhenUnmet,
};
use sealantern_contract::backup::BackupContentType;
use serde::de::{self, Deserializer, IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Serialize};

use super::condition_text;
use super::event::is_player_event;

/// 任务文件和设置文件的格式版本。
pub const FORMAT_VERSION: u32 = 1;

/// 一个任务的定义（文件里的内容，归属由所在实例目录决定）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutomationTaskEntry {
    pub id: String,
    pub name: String,
    pub icon: Option<String>,
    pub icon_color: Option<String>,
    pub enabled: bool,
    pub trigger: AutomationTrigger,
    pub actions: Vec<AutomationAction>,
    pub settings: AutomationSettings,
}

impl AutomationTaskEntry {
    /// 由提交的内容建立条目（丢弃 `server_id`）。
    pub fn from_draft(id: String, draft: AutomationTaskDraft) -> Self {
        Self {
            id,
            name: draft.name,
            icon: draft.icon,
            icon_color: draft.icon_color,
            enabled: draft.enabled,
            trigger: draft.trigger,
            actions: draft.actions,
            settings: draft.settings,
        }
    }

    /// 还原成提交格式（补上所属服务器）。
    pub fn to_draft(&self, server_id: &str) -> AutomationTaskDraft {
        AutomationTaskDraft {
            server_id: server_id.to_owned(),
            name: self.name.clone(),
            icon: self.icon.clone(),
            icon_color: self.icon_color.clone(),
            enabled: self.enabled,
            trigger: self.trigger.clone(),
            actions: self.actions.clone(),
            settings: self.settings.clone(),
        }
    }
}

/// 读出来的任务文件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskDocument {
    pub entry: AutomationTaskEntry,
    /// 文件里写的创建时间；手写的文件可能没有。
    pub created: Option<DateTime<FixedOffset>>,
}

/// 文件有误：第几行第几列（从 1 起，找不到位置时为空）、什么问题。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileProblem {
    pub line: Option<u32>,
    pub column: Option<u32>,
    pub message: RunMessage,
}

impl FileProblem {
    fn new(message: RunMessage) -> Self {
        Self { line: None, column: None, message }
    }
}

impl fmt::Display for FileProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message.code)?;
        for (key, value) in &self.message.params {
            write!(f, " {key}={value}")?;
        }
        if let (Some(line), Some(column)) = (self.line, self.column) {
            write!(f, " at line {line} column {column}")?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// 默认值（格式的一部分，和编辑页「添加步骤」的初始值一致）
// ---------------------------------------------------------------------------

const COMMAND_WHEN_UNMET: WhenUnmet = WhenUnmet::Fail;
const START_TIMEOUT: u32 = 300;
const START_WHEN_UNMET: WhenUnmet = WhenUnmet::Skip;
const STOP_FORCE_AFTER: u32 = 120;
const STOP_WHEN_UNMET: WhenUnmet = WhenUnmet::Skip;
const BACKUP_WHEN_RUNNING: BackupWhenRunning = BackupWhenRunning::Skip;
const LISTEN_TIMEOUT: u32 = 30;
const LOOP_VARIABLE: &str = "i";

fn default_backup_contents() -> Vec<BackupContentType> {
    vec![BackupContentType::World, BackupContentType::Config, BackupContentType::Plugins]
}

// ---------------------------------------------------------------------------
// 读
// ---------------------------------------------------------------------------

/// 我们自己报的错误在 serde_yaml 的错误文字里用这个符号包起来，读出来再还原成代码和参数，
/// 这样能沿用 serde_yaml 给的行列。
const MARK: char = '\u{1}';

fn fail<E: de::Error>(code: &str, params: &[(&str, &str)]) -> E {
    let mut text = format!("{MARK}{code}");
    for (key, value) in params {
        text.push(MARK);
        text.push_str(key);
        text.push('=');
        text.push_str(value);
    }
    text.push(MARK);
    E::custom(text)
}

/// serde_yaml 的错误换成 [`FileProblem`]。
fn problem_from(error: &serde_yaml::Error, code_for_others: &str) -> FileProblem {
    let location = error.location();
    let text = error.to_string();
    let message = match (text.find(MARK), text.rfind(MARK)) {
        (Some(start), Some(end)) if end > start => {
            let mut parts = text[start + 1..end].split(MARK);
            let code = parts.next().unwrap_or_default();
            let mut message = RunMessage::new(code);
            for part in parts {
                if let Some((key, value)) = part.split_once('=') {
                    message = message.with(key, value);
                }
            }
            message
        }
        _ => standard_message(&text, code_for_others),
    };
    FileProblem {
        line: location.as_ref().map(|at| at.line() as u32),
        column: location.as_ref().map(|at| at.column() as u32),
        message,
    }
}

/// serde 自己报的错误（缺键、不认识的键、类型不对）转成代码；认不出的原文放进 `detail`。
fn standard_message(text: &str, code_for_others: &str) -> RunMessage {
    let detail = text.split(" at line ").next().unwrap_or(text);
    let detail = detail
        .split_once(": ")
        .filter(|(path, _)| !path.contains(' '))
        .map_or(detail, |(_, rest)| rest);
    let quoted = |prefix: &str| {
        detail
            .strip_prefix(prefix)
            .and_then(|rest| rest.split('`').next())
            .map(str::to_owned)
    };
    if let Some(key) = quoted("missing field `") {
        return RunMessage::new("file_missing_key").with("key", key);
    }
    if let Some(key) = quoted("unknown field `") {
        return RunMessage::new("file_unknown_key").with("key", key);
    }
    if let Some(value) = quoted("unknown variant `") {
        return RunMessage::new("file_bad_value").with("value", value);
    }
    RunMessage::new(code_for_others).with("detail", detail)
}

/// 读任务文件。
pub fn parse(text: &str) -> Result<TaskDocument, FileProblem> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let value = parse_value(text)?;
    check_version(&value)?;
    let top: TaskTop =
        serde_yaml::from_str(text).map_err(|error| problem_from(&error, "file_content"))?;
    let id = top.id.0.trim().to_owned();
    if !valid_id(&id) {
        return Err(FileProblem::new(RunMessage::new("file_bad_id").with("id", id)));
    }
    let created = match top.created {
        Some(text) => Some(DateTime::parse_from_rfc3339(text.0.trim()).map_err(|_| {
            FileProblem::new(RunMessage::new("file_bad_created").with("value", text.0))
        })?),
        None => None,
    };
    let mut actions: Vec<AutomationAction> = top.steps.into_iter().map(|step| step.0).collect();
    assign_ids(&mut actions, "");
    Ok(TaskDocument {
        entry: AutomationTaskEntry {
            id,
            name: top.name.0,
            icon: top.icon.map(|text| text.0),
            icon_color: top.color.map(|text| text.0),
            enabled: top.enabled.unwrap_or(true),
            trigger: top.trigger.0,
            actions,
            settings: top
                .settings
                .map(SettingsNode::into_settings)
                .unwrap_or_default(),
        },
        created,
    })
}

/// 跨任务的设置。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AutomationFileSettings {
    /// 手动设的日志前缀规则（正则）；为空时自动识别。
    pub log_prefix: Option<String>,
    /// 现场识别服务端文件得出的日志格式（实例里没有识别结果时才识别），和识别依据。
    /// 服务端文件换了（路径、大小、修改时间对不上）就重新识别。
    pub detected_format: Option<DetectedFormat>,
}

/// 识别出的日志格式和依据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedFormat {
    /// `bukkit`、`vanilla`、`forge`、`fabric`，`bungee`（BungeeCord 一类代理端），
    /// 或 `none`（其他没有内置格式的，如 Velocity、基岩版）。
    pub family: String,
    /// 识别的服务端文件（相对实例目录）、大小、修改时间（Unix 秒）。
    pub file: String,
    pub size: u64,
    pub modified: i64,
}

/// 读设置文件。
pub fn parse_settings(text: &str) -> Result<AutomationFileSettings, FileProblem> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let value = parse_value(text)?;
    check_version(&value)?;
    let top: SettingsTop =
        serde_yaml::from_str(text).map_err(|error| problem_from(&error, "file_content"))?;
    Ok(AutomationFileSettings {
        log_prefix: top
            .log_prefix
            .map(|text| text.0)
            .filter(|text| !text.is_empty()),
        detected_format: top.detected_format.map(|detected| DetectedFormat {
            family: detected.family.0,
            file: detected.file.0,
            size: detected.size,
            modified: detected.modified,
        }),
    })
}

/// 第几步（和编辑页、执行记录一样的数法：从上往下，进入分支接着数）在文件里的行和列
/// （从 1 起）。内容检查只能给出第几步（读成任务以后不再有位置），卡片上要说清楚在哪一行，
/// 就再用能记位置的解析器扫一遍原文。只在报错时用；找不到（不是读成功的文件）时为空。
pub fn step_position(text: &str, step: u32) -> Option<(u32, u32)> {
    let root = yaml_tree(text)?;
    let YamlNode::Map(entries, _) = root else {
        return None;
    };
    let steps = entries
        .iter()
        .find(|(key, _)| key.text() == Some("steps"))?;
    let mut next = 0;
    find_step(&steps.1, step, &mut next).map(|marker| {
        let line = u32::try_from(marker.line()).unwrap_or(u32::MAX);
        let column = u32::try_from(marker.col() + 1).unwrap_or(u32::MAX);
        (line, column)
    })
}

/// 解析出来的 YAML 节点，带开始位置（只够找步骤用：不管锚点、标签、注释）。
enum YamlNode {
    Scalar(String, granit_parser::Marker),
    Seq(Vec<YamlNode>, granit_parser::Marker),
    Map(Vec<(YamlNode, YamlNode)>, granit_parser::Marker),
    Other(granit_parser::Marker),
}

impl YamlNode {
    fn text(&self) -> Option<&str> {
        match self {
            Self::Scalar(text, _) => Some(text),
            _ => None,
        }
    }

    fn start(&self) -> granit_parser::Marker {
        match self {
            Self::Scalar(_, at) | Self::Seq(_, at) | Self::Map(_, at) | Self::Other(at) => *at,
        }
    }
}

/// 第一个文档的根节点；解析不了时为空。
fn yaml_tree(text: &str) -> Option<YamlNode> {
    use granit_parser::{Event, Parser};
    let mut events = Parser::new_from_str(text).filter_map(|item| match item {
        Ok((Event::Comment { .. } | Event::Anchor { .. }, _)) => None,
        other => Some(other),
    });
    fn node<'a>(
        first: (Event<'a>, granit_parser::Span),
        events: &mut impl Iterator<
            Item = Result<(Event<'a>, granit_parser::Span), granit_parser::ScanError>,
        >,
    ) -> Option<YamlNode> {
        let (event, span) = first;
        Some(match event {
            Event::Scalar { value, .. } => YamlNode::Scalar(value.into_owned(), span.start),
            Event::SequenceStart { .. } => {
                let mut items = Vec::new();
                loop {
                    let next = events.next()?.ok()?;
                    if matches!(next.0, Event::SequenceEnd { .. }) {
                        break;
                    }
                    items.push(node(next, events)?);
                }
                YamlNode::Seq(items, span.start)
            }
            Event::MappingStart { .. } => {
                let mut entries = Vec::new();
                loop {
                    let next = events.next()?.ok()?;
                    if matches!(next.0, Event::MappingEnd { .. }) {
                        break;
                    }
                    let key = node(next, events)?;
                    let value = node(events.next()?.ok()?, events)?;
                    entries.push((key, value));
                }
                YamlNode::Map(entries, span.start)
            }
            _ => YamlNode::Other(span.start),
        })
    }
    loop {
        let (event, span) = events.next()?.ok()?;
        match event {
            Event::StreamStart { .. } | Event::DocumentStart { .. } => continue,
            Event::StreamEnd { .. } | Event::DocumentEnd { .. } => return None,
            _ => return node((event, span), &mut events),
        }
    }
}

/// 在步骤列表里数到第 `target` 步，返回它的位置。分支按动作自己的顺序数（和
/// `AutomationAction::branches` 一样），不按文件里键的先后。
fn find_step(steps: &YamlNode, target: u32, next: &mut u32) -> Option<granit_parser::Marker> {
    let YamlNode::Seq(items, _) = steps else {
        return None;
    };
    for item in items {
        *next += 1;
        if *next == target {
            return Some(item.start());
        }
        let YamlNode::Map(entries, _) = item else {
            continue;
        };
        let has = |key: &str| entries.iter().any(|(name, _)| name.text() == Some(key));
        let branches: &[&str] = if has("listen") {
            &["then", "on_timeout"]
        } else if has("if") {
            &["then", "else"]
        } else if has("loop") {
            &["do", "else"]
        } else {
            &[]
        };
        for branch in branches {
            if let Some((_, value)) = entries
                .iter()
                .find(|(name, _)| name.text() == Some(*branch))
                && let Some(found) = find_step(value, target, next)
            {
                return Some(found);
            }
        }
    }
    None
}

/// 读不出来的文件里尽量找出 id 和名字（显示坏文件、判断任务是不是还在用）。
pub fn lenient_identity(text: &str) -> (Option<String>, Option<String>) {
    let field = |name: &str| {
        text.lines().find_map(|line| {
            let rest = line.strip_prefix(name)?.strip_prefix(':')?;
            let value = rest.split(" #").next().unwrap_or(rest).trim();
            let value = value
                .strip_prefix('\'')
                .and_then(|value| value.strip_suffix('\''))
                .or_else(|| {
                    value
                        .strip_prefix('"')
                        .and_then(|value| value.strip_suffix('"'))
                })
                .unwrap_or(value);
            (!value.is_empty()).then(|| value.to_owned())
        })
    };
    (field("id").filter(|id| valid_id(id)), field("name"))
}

/// 任务 id 最长多少个字符。
pub const ID_MAX_LEN: usize = 64;

/// id：字母、数字、`-`、`_`，软件新建时用 UUID，手写的可以起好记的名字。
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= ID_MAX_LEN
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// 先整体解析一遍：语法错、重复的键、多个文档都在这里报；顺便检查锚点。
fn parse_value(text: &str) -> Result<serde_yaml::Value, FileProblem> {
    if let Some((line, column)) = find_anchor(text) {
        return Err(FileProblem {
            line: Some(line),
            column: Some(column),
            message: RunMessage::new("file_anchor"),
        });
    }
    let value: serde_yaml::Value =
        serde_yaml::from_str(text).map_err(|error| problem_from(&error, "file_syntax"))?;
    if !value.is_mapping() {
        return Err(FileProblem::new(RunMessage::new("file_not_mapping")));
    }
    Ok(value)
}

fn check_version(value: &serde_yaml::Value) -> Result<(), FileProblem> {
    let Some(raw) = value.get("version") else {
        return Err(FileProblem::new(RunMessage::new("file_missing_key").with("key", "version")));
    };
    match raw.as_u64() {
        Some(version) if version == u64::from(FORMAT_VERSION) => Ok(()),
        Some(version) if version > u64::from(FORMAT_VERSION) => {
            Err(FileProblem::new(RunMessage::new("file_too_new").with("version", version)))
        }
        Some(version) => {
            Err(FileProblem::new(RunMessage::new("file_bad_version").with("version", version)))
        }
        // 写了但不是整数（`version: "1"`、`1.0`）：说版本不对，不说没写
        None => {
            let text = serde_yaml::to_string(raw).unwrap_or_default();
            Err(FileProblem::new(
                RunMessage::new("file_bad_version").with("version", text.trim()),
            ))
        }
    }
}

/// 找 YAML 锚点、引用和合并键（不支持）。只看引号、注释、块文字外面的部分，
/// 锚点和引用只可能出现在一个值的开头，所以普通文字里的 `*`、`&` 不会被误判。
fn find_anchor(text: &str) -> Option<(u32, u32)> {
    // 块文字（`|`、`>`）的内容：比引入它的那一行缩进更深的行
    let mut block_indent: Option<usize> = None;
    for (index, line) in text.lines().enumerate() {
        let indent = line.len() - line.trim_start().len();
        if let Some(parent) = block_indent {
            if line.trim().is_empty() || indent > parent {
                continue;
            }
            block_indent = None;
        }
        let mut quote: Option<char> = None;
        let mut previous = ' ';
        let mut at_value_start = true;
        let chars: Vec<(usize, char)> = line.char_indices().collect();
        for (position, &(byte, c)) in chars.iter().enumerate() {
            match quote {
                Some('\'') if c == '\'' => quote = None,
                Some('"') if c == '"' && previous != '\\' => quote = None,
                Some(_) => {}
                None => {
                    if c == '#' && (previous == ' ' || byte == 0) {
                        break;
                    }
                    if at_value_start && (c == '&' || c == '*') {
                        return Some((index as u32 + 1, position as u32 + 1));
                    }
                    if at_value_start && c == '<' && line[byte..].starts_with("<<:") {
                        return Some((index as u32 + 1, position as u32 + 1));
                    }
                    if at_value_start && (c == '\'' || c == '"') {
                        quote = Some(c);
                    }
                    at_value_start = match c {
                        ' ' | '\t' => at_value_start,
                        '-' | '[' | '{' | ',' | '?' => true,
                        ':' => chars.get(position + 1).is_none_or(|(_, next)| *next == ' '),
                        _ => false,
                    };
                }
            }
            previous = c;
        }
        let content = line.split(" #").next().unwrap_or(line).trim_end();
        if quote.is_none()
            && content
                .rsplit([' ', ':'])
                .next()
                .is_some_and(|tail| tail.starts_with(['|', '>']) && tail.len() <= 3)
            && (content.ends_with(": |")
                || content.contains(": |")
                || content.contains(": >")
                || content.trim_start().starts_with("- |")
                || content.trim_start().starts_with("- >"))
        {
            block_indent = Some(indent);
        }
    }
    None
}

/// 按位置给步骤编 id（`3`、`3.then.1`），和读文件时生成的一样。
pub fn renumber_ids(actions: &mut [AutomationAction]) {
    assign_ids(actions, "");
}

fn assign_ids(actions: &mut [AutomationAction], prefix: &str) {
    for (index, action) in actions.iter_mut().enumerate() {
        let id = format!("{prefix}{}", index + 1);
        let branch = |name: &str| format!("{id}.{name}.");
        match action {
            AutomationAction::Listen { on_match, on_timeout, .. } => {
                assign_ids(on_match, &branch("then"));
                assign_ids(on_timeout, &branch("on_timeout"));
            }
            AutomationAction::If { on_true, on_false, .. } => {
                assign_ids(on_true, &branch("then"));
                assign_ids(on_false, &branch("else"));
            }
            AutomationAction::Loop { body, on_exit_unmet, .. } => {
                assign_ids(body, &branch("do"));
                assign_ids(on_exit_unmet, &branch("else"));
            }
            _ => {}
        }
        set_id(action, id);
    }
}

fn set_id(action: &mut AutomationAction, value: String) {
    match action {
        AutomationAction::Command { id, .. }
        | AutomationAction::Wait { id, .. }
        | AutomationAction::Start { id, .. }
        | AutomationAction::Stop { id, .. }
        | AutomationAction::Restart { id, .. }
        | AutomationAction::Backup { id, .. }
        | AutomationAction::Notify { id, .. }
        | AutomationAction::Listen { id, .. }
        | AutomationAction::RecordStart { id }
        | AutomationAction::RecordStop { id }
        | AutomationAction::End { id, .. }
        | AutomationAction::If { id, .. }
        | AutomationAction::Loop { id, .. }
        | AutomationAction::SetVariable { id, .. }
        | AutomationAction::Break { id }
        | AutomationAction::Continue { id } => *id = value,
    }
}

// ---- 文件顶层 ----

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskTop {
    #[allow(dead_code)]
    version: u32,
    id: Text,
    name: Text,
    #[serde(default)]
    created: Option<Text>,
    #[serde(default)]
    icon: Option<Text>,
    #[serde(default)]
    color: Option<Text>,
    #[serde(default)]
    enabled: Option<bool>,
    trigger: TriggerNode,
    steps: Vec<StepNode>,
    #[serde(default)]
    settings: Option<SettingsNode>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingsTop {
    #[allow(dead_code)]
    version: u32,
    #[serde(default)]
    log_prefix: Option<Text>,
    #[serde(default)]
    detected_format: Option<DetectedNode>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DetectedNode {
    family: Text,
    file: Text,
    size: u64,
    modified: i64,
}

// ---- 基本值 ----

/// 文字。数字、真假也当文字收下（`loop: 3`、`name: 2024`）。
struct Text(String);

impl<'de> Deserialize<'de> for Text {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct TextVisitor;
        impl Visitor<'_> for TextVisitor {
            type Value = Text;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("text")
            }
            fn visit_str<E: de::Error>(self, value: &str) -> Result<Text, E> {
                Ok(Text(value.to_owned()))
            }
            fn visit_i64<E: de::Error>(self, value: i64) -> Result<Text, E> {
                Ok(Text(value.to_string()))
            }
            fn visit_u64<E: de::Error>(self, value: u64) -> Result<Text, E> {
                Ok(Text(value.to_string()))
            }
            fn visit_f64<E: de::Error>(self, value: f64) -> Result<Text, E> {
                Ok(Text(value.to_string()))
            }
            fn visit_bool<E: de::Error>(self, value: bool) -> Result<Text, E> {
                Ok(Text(value.to_string()))
            }
        }
        deserializer.deserialize_any(TextVisitor)
    }
}

/// 带单位的时长，换成秒。
struct Seconds(u32);

impl<'de> Deserialize<'de> for Seconds {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct SecondsVisitor;
        impl Visitor<'_> for SecondsVisitor {
            type Value = Seconds;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a duration like 30s, 5m or 1h30m")
            }
            fn visit_str<E: de::Error>(self, value: &str) -> Result<Seconds, E> {
                parse_duration(value)
                    .map(Seconds)
                    .ok_or_else(|| fail("file_bad_duration", &[("value", value)]))
            }
            fn visit_i64<E: de::Error>(self, value: i64) -> Result<Seconds, E> {
                Err(fail("file_duration_unit", &[("value", &value.to_string())]))
            }
            fn visit_u64<E: de::Error>(self, value: u64) -> Result<Seconds, E> {
                Err(fail("file_duration_unit", &[("value", &value.to_string())]))
            }
            fn visit_f64<E: de::Error>(self, value: f64) -> Result<Seconds, E> {
                Err(fail("file_duration_unit", &[("value", &value.to_string())]))
            }
        }
        deserializer.deserialize_any(SecondsVisitor)
    }
}

/// `1h30m`、`45s`、`2m` 换成秒；单位从大到小、每种最多一次。
pub fn parse_duration(text: &str) -> Option<u32> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let mut total: u64 = 0;
    let mut number = String::new();
    let mut last_unit = u64::MAX;
    for c in text.chars() {
        if c.is_ascii_digit() {
            number.push(c);
            continue;
        }
        let unit = match c {
            'h' => 3600,
            'm' => 60,
            's' => 1,
            _ => return None,
        };
        if number.is_empty() || unit >= last_unit {
            return None;
        }
        total = total.checked_add(number.parse::<u64>().ok()?.checked_mul(unit)?)?;
        number.clear();
        last_unit = unit;
    }
    if !number.is_empty() {
        return None;
    }
    u32::try_from(total).ok()
}

/// 秒数写成带单位的时长，用能整除的最大单位组合（`90` → `1m30s`）。
pub fn format_duration(seconds: u32) -> String {
    if seconds == 0 {
        return "0s".into();
    }
    let mut out = String::new();
    let (hours, rest) = (seconds / 3600, seconds % 3600);
    let (minutes, secs) = (rest / 60, rest % 60);
    if hours > 0 {
        out.push_str(&format!("{hours}h"));
    }
    if minutes > 0 {
        out.push_str(&format!("{minutes}m"));
    }
    if secs > 0 {
        out.push_str(&format!("{secs}s"));
    }
    out
}

/// 按名字读一个枚举值（`skip`、`player_join`），名字和软件内部的 snake_case 一致。
fn named<T: for<'a> Deserialize<'a>, E: de::Error>(value: &str, what: &str) -> Result<T, E> {
    serde_yaml::from_value(serde_yaml::Value::String(value.to_owned()))
        .map_err(|_| fail("file_bad_value", &[("what", what), ("value", value)]))
}

fn name_of<T: Serialize>(value: &T) -> String {
    match serde_yaml::to_value(value) {
        Ok(serde_yaml::Value::String(name)) => name,
        _ => String::new(),
    }
}

/// 名字里带 `/` 的是插件的：返回插件 ID（`/x` 简写没有插件 ID 时为空）。
fn plugin_of(name: &str) -> Option<&str> {
    name.split_once('/').map(|(plugin, _)| plugin)
}

fn plugin_required<E: de::Error>(name: &str) -> E {
    match plugin_of(name) {
        Some(plugin) if !plugin.is_empty() => fail("file_plugin_required", &[("plugin", plugin)]),
        _ => fail("file_plugin_shorthand", &[("key", name)]),
    }
}

/// 条件：一行表达式。
struct ConditionNode(ConditionGroup);

impl<'de> Deserialize<'de> for ConditionNode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = Text::deserialize(deserializer)?.0;
        condition_text::parse(&text)
            .map(ConditionNode)
            .map_err(|error| {
                let mut params: Vec<(String, String)> = vec![
                    ("code".into(), error.message.code.clone()),
                    ("line".into(), error.line.to_string()),
                    ("column".into(), error.column.to_string()),
                ];
                params.extend(error.message.params);
                let refs: Vec<(&str, &str)> = params
                    .iter()
                    .map(|(key, value)| (key.as_str(), value.as_str()))
                    .collect();
                fail("file_bad_condition", &refs)
            })
    }
}

// ---- 触发方式和事件 ----

struct TriggerNode(AutomationTrigger);

impl<'de> Deserialize<'de> for TriggerNode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct TriggerVisitor;
        impl<'de> Visitor<'de> for TriggerVisitor {
            type Value = TriggerNode;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("`schedule: ...` or `event: ...`")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<TriggerNode, A::Error> {
                let mut schedule = None;
                let mut event = EventParts::default();
                while let Some(key) = map.next_key::<String>()? {
                    if key == "schedule" {
                        schedule = Some(map.next_value::<Text>()?.0);
                    } else {
                        event.read(&key, &mut map)?;
                    }
                }
                match (schedule, event.event.is_some()) {
                    (Some(cron_expression), false) if event.is_empty() => {
                        Ok(TriggerNode(AutomationTrigger::Schedule { cron_expression }))
                    }
                    (Some(_), _) => Err(fail("file_trigger_both", &[])),
                    (None, true) => Ok(TriggerNode(AutomationTrigger::Event(event.finish()?))),
                    (None, false) => Err(fail("file_trigger_missing", &[])),
                }
            }
        }
        deserializer.deserialize_any(TriggerVisitor)
    }
}

/// 一个事件块：`event` 加这个事件的筛选项。触发方式和「监听」共用。
#[derive(Default)]
struct EventParts {
    event: Option<AutomationEventKind>,
    players: Option<Vec<String>>,
    keyword: Option<String>,
    prefix_pattern: Option<String>,
    body_pattern: Option<String>,
}

impl EventParts {
    fn read<'de, A: MapAccess<'de>>(&mut self, key: &str, map: &mut A) -> Result<(), A::Error> {
        match key {
            "event" => {
                let name = map.next_value::<Text>()?.0;
                if name.contains('/') {
                    return Err(plugin_required(&name));
                }
                self.event = Some(named(&name, "event")?);
            }
            "players" => {
                self.players = Some(
                    map.next_value::<Vec<Text>>()?
                        .into_iter()
                        .map(|text| text.0)
                        .collect(),
                );
            }
            "keyword" => self.keyword = Some(map.next_value::<Text>()?.0),
            "prefix_pattern" => self.prefix_pattern = Some(map.next_value::<Text>()?.0),
            "body_pattern" => self.body_pattern = Some(map.next_value::<Text>()?.0),
            other if other.contains('/') => {
                map.next_value::<IgnoredAny>()?;
                return Err(plugin_required(other));
            }
            other => {
                map.next_value::<IgnoredAny>()?;
                return Err(fail("file_unknown_key", &[("key", other)]));
            }
        }
        Ok(())
    }

    fn is_empty(&self) -> bool {
        self.event.is_none()
            && self.players.is_none()
            && self.keyword.is_none()
            && self.prefix_pattern.is_none()
            && self.body_pattern.is_none()
    }

    fn finish<E: de::Error>(self) -> Result<EventMatcher, E> {
        let event = self
            .event
            .ok_or_else(|| fail("file_missing_key", &[("key", "event")]))?;
        let event_name = name_of(&event);
        let not_for = |option: &str| {
            fail("file_option_not_for_event", &[("key", option), ("event", &event_name)])
        };
        if self.players.is_some() && !is_player_event(event) {
            return Err(not_for("players"));
        }
        if self.keyword.is_some() && event != AutomationEventKind::PlayerChat {
            return Err(not_for("keyword"));
        }
        if event != AutomationEventKind::Custom {
            if self.prefix_pattern.is_some() {
                return Err(not_for("prefix_pattern"));
            }
            if self.body_pattern.is_some() {
                return Err(not_for("body_pattern"));
            }
        }
        Ok(EventMatcher {
            event,
            players: self.players.unwrap_or_default(),
            keyword: self.keyword.unwrap_or_default(),
            prefix_pattern: self.prefix_pattern.unwrap_or_default(),
            body_pattern: self.body_pattern.unwrap_or_default(),
        })
    }
}

/// 监听的事件：只写事件名，或者一个事件块。
struct EventNode(EventMatcher);

impl<'de> Deserialize<'de> for EventNode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct EventVisitor;
        impl<'de> Visitor<'de> for EventVisitor {
            type Value = EventNode;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an event name or `{event: ..., ...}`")
            }
            fn visit_str<E: de::Error>(self, value: &str) -> Result<EventNode, E> {
                if value.contains('/') {
                    return Err(plugin_required(value));
                }
                let parts = EventParts {
                    event: Some(named(value, "event")?),
                    ..EventParts::default()
                };
                parts.finish().map(EventNode)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<EventNode, A::Error> {
                let mut parts = EventParts::default();
                while let Some(key) = map.next_key::<String>()? {
                    parts.read(&key, &mut map)?;
                }
                parts.finish().map(EventNode)
            }
        }
        deserializer.deserialize_any(EventVisitor)
    }
}

// ---- 步骤 ----

struct StepNode(AutomationAction);

/// 步骤类型键上的值（主参数）。
enum Main {
    None,
    Text(String),
    Seconds(u32),
    Event(EventMatcher),
    Condition(ConditionGroup),
    Contents(Vec<BackupContentType>),
    End(bool),
}

/// 一个步骤上写了的选项。每个选项的值类型固定，读到就能解析。
#[derive(Default)]
struct Options {
    when_unmet: Option<WhenUnmet>,
    wait_ready: Option<bool>,
    timeout: Option<u32>,
    /// 外层 `None`：没写；`Some(None)`：写了 `never`。
    force_after: Option<Option<u32>>,
    when_running: Option<BackupWhenRunning>,
    message: Option<String>,
    then: Option<Vec<AutomationAction>>,
    otherwise: Option<Vec<AutomationAction>>,
    body: Option<Vec<AutomationAction>>,
    on_timeout: Option<Vec<AutomationAction>>,
    variable: Option<String>,
    until: Option<ConditionGroup>,
    check: Option<ExitCheck>,
    to: Option<String>,
}

impl Options {
    /// 写了的选项名，检查是否适用于这种步骤。
    fn written(&self) -> Vec<&'static str> {
        let mut keys = Vec::new();
        let mut add = |written: bool, key| {
            if written {
                keys.push(key);
            }
        };
        add(self.when_unmet.is_some(), "when_unmet");
        add(self.wait_ready.is_some(), "wait_ready");
        add(self.timeout.is_some(), "timeout");
        add(self.force_after.is_some(), "force_after");
        add(self.when_running.is_some(), "when_running");
        add(self.message.is_some(), "message");
        add(self.then.is_some(), "then");
        add(self.otherwise.is_some(), "else");
        add(self.body.is_some(), "do");
        add(self.on_timeout.is_some(), "on_timeout");
        add(self.variable.is_some(), "as");
        add(self.until.is_some(), "until");
        add(self.check.is_some(), "check");
        add(self.to.is_some(), "to");
        keys
    }
}

/// 步骤类型和它能用的选项。
const STEP_OPTIONS: &[(&str, &[&str])] = &[
    ("command", &["when_unmet"]),
    ("wait", &[]),
    ("start", &["wait_ready", "timeout", "when_unmet"]),
    ("stop", &["force_after", "when_unmet"]),
    ("restart", &["wait_ready", "timeout"]),
    ("backup", &["when_running"]),
    ("notify", &["message"]),
    ("listen", &["timeout", "then", "on_timeout"]),
    ("record_start", &[]),
    ("record_stop", &[]),
    ("end", &[]),
    ("if", &["then", "else"]),
    ("loop", &["as", "until", "check", "do", "else"]),
    ("set", &["to"]),
    ("break", &[]),
    ("continue", &[]),
];

fn is_step_type(key: &str) -> bool {
    STEP_OPTIONS.iter().any(|(name, _)| *name == key)
}

impl<'de> Deserialize<'de> for StepNode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct StepVisitor;
        impl<'de> Visitor<'de> for StepVisitor {
            type Value = StepNode;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a step")
            }
            fn visit_str<E: de::Error>(self, value: &str) -> Result<StepNode, E> {
                if value.contains('/') {
                    return Err(plugin_required(value));
                }
                if !is_step_type(value) {
                    return Err(fail("file_unknown_step", &[("step", value)]));
                }
                build_step(value, Main::None, Options::default()).map(StepNode)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<StepNode, A::Error> {
                let mut kind: Option<(String, Main)> = None;
                let mut options = Options::default();
                while let Some(key) = map.next_key::<String>()? {
                    if is_step_type(&key) {
                        if let Some((first, _)) = &kind {
                            return Err(fail(
                                "file_two_steps",
                                &[("first", first), ("second", &key)],
                            ));
                        }
                        let main = read_main(&key, &mut map)?;
                        kind = Some((key, main));
                        continue;
                    }
                    match key.as_str() {
                        "when_unmet" => {
                            options.when_unmet =
                                Some(named(&map.next_value::<Text>()?.0, "when_unmet")?);
                        }
                        "wait_ready" => options.wait_ready = Some(map.next_value()?),
                        "timeout" => options.timeout = Some(map.next_value::<Seconds>()?.0),
                        "force_after" => {
                            let text = map.next_value::<Text>()?.0;
                            options.force_after = Some(if text.trim() == "never" {
                                None
                            } else {
                                Some(parse_duration(&text).ok_or_else(|| {
                                    fail("file_bad_duration", &[("value", &text)])
                                })?)
                            });
                        }
                        "when_running" => {
                            options.when_running =
                                Some(named(&map.next_value::<Text>()?.0, "when_running")?);
                        }
                        "message" => options.message = Some(map.next_value::<Text>()?.0),
                        "then" => options.then = Some(steps(map.next_value()?)),
                        "else" => options.otherwise = Some(steps(map.next_value()?)),
                        "do" => options.body = Some(steps(map.next_value()?)),
                        "on_timeout" => options.on_timeout = Some(steps(map.next_value()?)),
                        "as" => options.variable = Some(map.next_value::<Text>()?.0),
                        "until" => options.until = Some(map.next_value::<ConditionNode>()?.0),
                        "check" => {
                            let text = map.next_value::<Text>()?.0;
                            options.check = Some(match text.trim() {
                                "before" => ExitCheck::BeforeRound,
                                "after" => ExitCheck::AfterRound,
                                _ => {
                                    return Err(fail(
                                        "file_bad_value",
                                        &[("what", "check"), ("value", &text)],
                                    ));
                                }
                            });
                        }
                        "to" => options.to = Some(map.next_value::<Text>()?.0),
                        other if other.contains('/') => {
                            map.next_value::<IgnoredAny>()?;
                            return Err(plugin_required(other));
                        }
                        other => {
                            map.next_value::<IgnoredAny>()?;
                            return Err(fail("file_unknown_key", &[("key", other)]));
                        }
                    }
                }
                let Some((kind, main)) = kind else {
                    return Err(fail("file_step_missing_type", &[]));
                };
                build_step(&kind, main, options).map(StepNode)
            }
        }
        deserializer.deserialize_any(StepVisitor)
    }
}

fn steps(nodes: Vec<StepNode>) -> Vec<AutomationAction> {
    nodes.into_iter().map(|node| node.0).collect()
}

/// 读步骤类型键上的值。
fn read_main<'de, A: MapAccess<'de>>(kind: &str, map: &mut A) -> Result<Main, A::Error> {
    Ok(match kind {
        "command" | "notify" | "loop" | "set" => Main::Text(map.next_value::<Text>()?.0),
        "wait" => Main::Seconds(map.next_value::<Seconds>()?.0),
        "listen" => Main::Event(map.next_value::<EventNode>()?.0),
        "if" => Main::Condition(map.next_value::<ConditionNode>()?.0),
        "end" => {
            let text = map.next_value::<Text>()?.0;
            Main::End(match text.trim() {
                "success" => true,
                "failure" => false,
                _ => return Err(fail("file_bad_value", &[("what", "end"), ("value", &text)])),
            })
        }
        "backup" => match map.next_value::<Option<Vec<Text>>>()? {
            Some(names) => Main::Contents(
                names
                    .into_iter()
                    .map(|name| named(&name.0, "backup"))
                    .collect::<Result<_, _>>()?,
            ),
            None => Main::None,
        },
        _ => {
            // 没有主参数的步骤：`- stop:` 后面不写东西
            if map.next_value::<Option<IgnoredAny>>()?.is_some() {
                return Err(fail("file_step_takes_no_value", &[("step", kind)]));
            }
            Main::None
        }
    })
}

fn build_step<E: de::Error>(
    kind: &str,
    main: Main,
    options: Options,
) -> Result<AutomationAction, E> {
    let allowed = STEP_OPTIONS
        .iter()
        .find(|(name, _)| *name == kind)
        .map_or(&[][..], |(_, allowed)| *allowed);
    if let Some(key) = options
        .written()
        .into_iter()
        .find(|key| !allowed.contains(key))
    {
        return Err(fail("file_option_not_for_step", &[("key", key), ("step", kind)]));
    }
    if options.check.is_some() && options.until.is_none() {
        return Err(fail("file_check_without_until", &[]));
    }
    let needs = || fail::<E>("file_step_needs_value", &[("step", kind)]);
    let id = String::new();
    Ok(match (kind, main) {
        ("command", Main::Text(text)) => AutomationAction::Command {
            id,
            text,
            when_unmet: options.when_unmet.unwrap_or(COMMAND_WHEN_UNMET),
        },
        ("wait", Main::Seconds(seconds)) => AutomationAction::Wait { id, seconds },
        ("start", Main::None) => AutomationAction::Start {
            id,
            wait_ready: options.wait_ready.unwrap_or(true),
            timeout_seconds: options.timeout.unwrap_or(START_TIMEOUT),
            when_unmet: options.when_unmet.unwrap_or(START_WHEN_UNMET),
        },
        ("stop", Main::None) => AutomationAction::Stop {
            id,
            force_after_seconds: options.force_after.unwrap_or(Some(STOP_FORCE_AFTER)),
            when_unmet: options.when_unmet.unwrap_or(STOP_WHEN_UNMET),
        },
        ("restart", Main::None) => AutomationAction::Restart {
            id,
            wait_ready: options.wait_ready.unwrap_or(true),
            timeout_seconds: options.timeout.unwrap_or(START_TIMEOUT),
        },
        ("backup", main @ (Main::None | Main::Contents(_))) => AutomationAction::Backup {
            id,
            contents: match main {
                Main::Contents(contents) => contents,
                _ => default_backup_contents(),
            },
            when_running: options.when_running.unwrap_or(BACKUP_WHEN_RUNNING),
        },
        ("notify", Main::Text(title)) => AutomationAction::Notify {
            id,
            title,
            message: options.message.unwrap_or_default(),
        },
        ("listen", Main::Event(matcher)) => AutomationAction::Listen {
            id,
            matcher,
            timeout_seconds: options.timeout.unwrap_or(LISTEN_TIMEOUT),
            on_match: options.then.unwrap_or_default(),
            on_timeout: options.on_timeout.unwrap_or_default(),
        },
        ("record_start", Main::None) => AutomationAction::RecordStart { id },
        ("record_stop", Main::None) => AutomationAction::RecordStop { id },
        ("end", Main::End(success)) => AutomationAction::End { id, success },
        ("if", Main::Condition(condition)) => AutomationAction::If {
            id,
            condition,
            on_true: options.then.unwrap_or_default(),
            on_false: options.otherwise.unwrap_or_default(),
        },
        ("loop", Main::Text(times)) => AutomationAction::Loop {
            id,
            times,
            variable: options.variable.unwrap_or_else(|| LOOP_VARIABLE.into()),
            exit: options.until.map(|condition| LoopExit {
                check: options.check.unwrap_or(ExitCheck::BeforeRound),
                condition,
            }),
            body: options.body.unwrap_or_default(),
            on_exit_unmet: options.otherwise.unwrap_or_default(),
        },
        ("set", Main::Text(name)) => AutomationAction::SetVariable {
            id,
            name,
            value: options
                .to
                .ok_or_else(|| fail::<E>("file_set_needs_to", &[]))?,
        },
        ("break", Main::None) => AutomationAction::Break { id },
        ("continue", Main::None) => AutomationAction::Continue { id },
        _ => return Err(needs()),
    })
}

// ---- 执行规则 ----

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingsNode {
    #[serde(default)]
    when_running: Option<WhenRunning>,
    #[serde(default)]
    queue_limit: Option<u32>,
    #[serde(default)]
    rate_limit_per_minute: Option<u32>,
    #[serde(default)]
    skip_notice: Option<SkipNotice>,
    #[serde(default)]
    failure_notice: Option<FailureNotice>,
    #[serde(default)]
    catch_up: Option<bool>,
    #[serde(default)]
    catch_up_limit: Option<u32>,
    #[serde(default)]
    max_depth: Option<u32>,
    #[serde(default)]
    listen_max: Option<Seconds>,
    #[serde(default)]
    keep_runs: Option<u32>,
    #[serde(default)]
    max_runs: Option<u32>,
}

impl SettingsNode {
    fn into_settings(self) -> AutomationSettings {
        let defaults = AutomationSettings::default();
        AutomationSettings {
            when_running: self.when_running.unwrap_or(defaults.when_running),
            queue_limit: self.queue_limit.unwrap_or(defaults.queue_limit),
            rate_limit_per_minute: self
                .rate_limit_per_minute
                .unwrap_or(defaults.rate_limit_per_minute),
            skip_notice: self.skip_notice.unwrap_or(defaults.skip_notice),
            failure_notice: self.failure_notice.unwrap_or(defaults.failure_notice),
            catch_up: self.catch_up.unwrap_or(defaults.catch_up),
            catch_up_limit: self.catch_up_limit.unwrap_or(defaults.catch_up_limit),
            max_depth: self.max_depth.unwrap_or(defaults.max_depth),
            listen_max_seconds: self
                .listen_max
                .map_or(defaults.listen_max_seconds, |seconds| seconds.0),
            keep_runs: self.keep_runs.or(defaults.keep_runs),
            max_runs: self.max_runs.or(defaults.max_runs),
        }
    }
}

// ---------------------------------------------------------------------------
// 写
// ---------------------------------------------------------------------------

/// 写任务文件。
pub fn write(entry: &AutomationTaskEntry, created: DateTime<FixedOffset>) -> String {
    let mut out = Writer::default();
    out.line(0, &format!("version: {FORMAT_VERSION}"));
    out.line(0, &format!("id: {}", entry.id));
    out.key_text(0, "name", &entry.name);
    out.line(
        0,
        &format!("created: {}", created.to_rfc3339_opts(chrono::SecondsFormat::Secs, false)),
    );
    if let Some(icon) = &entry.icon {
        out.key_text(0, "icon", icon);
    }
    if let Some(color) = &entry.icon_color {
        out.key_text(0, "color", color);
    }
    if !entry.enabled {
        out.line(0, "enabled: false");
    }
    out.line(0, "trigger:");
    match &entry.trigger {
        AutomationTrigger::Schedule { cron_expression } => {
            out.key_text(2, "schedule", cron_expression);
        }
        AutomationTrigger::Event(matcher) => out.event_block(2, matcher),
    }
    if entry.actions.is_empty() {
        out.line(0, "steps: []");
    } else {
        out.line(0, "steps:");
        out.steps(2, &entry.actions);
    }
    out.settings(&entry.settings);
    out.0
}

/// 写设置文件。
pub fn write_settings(settings: &AutomationFileSettings) -> String {
    let mut out = Writer::default();
    out.line(0, &format!("version: {FORMAT_VERSION}"));
    if let Some(prefix) = &settings.log_prefix {
        out.key_text(0, "log_prefix", prefix);
    }
    if let Some(detected) = &settings.detected_format {
        out.line(0, "detected_format:");
        out.key_text(2, "family", &detected.family);
        out.key_text(2, "file", &detected.file);
        out.line(2, &format!("size: {}", detected.size));
        out.line(2, &format!("modified: {}", detected.modified));
    }
    out.0
}

#[derive(Default)]
struct Writer(String);

impl Writer {
    fn line(&mut self, indent: usize, text: &str) {
        self.0.push_str(&" ".repeat(indent));
        self.0.push_str(text);
        self.0.push('\n');
    }

    /// `key: '文字'`；多行的用块文字。
    fn key_text(&mut self, indent: usize, key: &str, value: &str) {
        match block_text(value) {
            Some((indicator, lines)) => {
                self.line(indent, &format!("{key}: {indicator}"));
                for line in lines {
                    if line.is_empty() {
                        self.0.push('\n');
                    } else {
                        self.line(indent + 2, line);
                    }
                }
            }
            None => self.line(indent, &format!("{key}: {}", quote(value))),
        }
    }

    fn event_block(&mut self, indent: usize, matcher: &EventMatcher) {
        self.line(indent, &format!("event: {}", name_of(&matcher.event)));
        if !matcher.players.is_empty() {
            let players: Vec<String> = matcher.players.iter().map(|player| quote(player)).collect();
            self.line(indent, &format!("players: [{}]", players.join(", ")));
        }
        if !matcher.keyword.is_empty() {
            self.key_text(indent, "keyword", &matcher.keyword);
        }
        if !matcher.prefix_pattern.is_empty() {
            self.key_text(indent, "prefix_pattern", &matcher.prefix_pattern);
        }
        if !matcher.body_pattern.is_empty() {
            self.key_text(indent, "body_pattern", &matcher.body_pattern);
        }
    }

    fn steps(&mut self, indent: usize, actions: &[AutomationAction]) {
        for action in actions {
            self.step(indent, action);
        }
    }

    /// 一个步骤：`- 类型: 主参数`，选项和类型键并列（缩进比 `-` 多两格）。
    fn step(&mut self, indent: usize, action: &AutomationAction) {
        let inner = indent + 2;
        let dash = |kind: &str| format!("- {kind}");
        match action {
            AutomationAction::Command { text, when_unmet, .. } => {
                self.dash_text(indent, "command", text);
                if *when_unmet != COMMAND_WHEN_UNMET {
                    self.line(inner, &format!("when_unmet: {}", name_of(when_unmet)));
                }
            }
            AutomationAction::Wait { seconds, .. } => {
                self.line(indent, &format!("- wait: {}", format_duration(*seconds)));
            }
            AutomationAction::Start {
                wait_ready, timeout_seconds, when_unmet, ..
            } => {
                let options = [
                    (!*wait_ready).then(|| "wait_ready: false".to_owned()),
                    (*timeout_seconds != START_TIMEOUT)
                        .then(|| format!("timeout: {}", format_duration(*timeout_seconds))),
                    (*when_unmet != START_WHEN_UNMET)
                        .then(|| format!("when_unmet: {}", name_of(when_unmet))),
                ];
                self.bare_with_options(indent, "start", &options);
            }
            AutomationAction::Stop { force_after_seconds, when_unmet, .. } => {
                let options = [
                    (*force_after_seconds != Some(STOP_FORCE_AFTER)).then(|| {
                        format!(
                            "force_after: {}",
                            force_after_seconds.map_or_else(|| "never".to_owned(), format_duration)
                        )
                    }),
                    (*when_unmet != STOP_WHEN_UNMET)
                        .then(|| format!("when_unmet: {}", name_of(when_unmet))),
                ];
                self.bare_with_options(indent, "stop", &options);
            }
            AutomationAction::Restart { wait_ready, timeout_seconds, .. } => {
                let options = [
                    (!*wait_ready).then(|| "wait_ready: false".to_owned()),
                    (*timeout_seconds != START_TIMEOUT)
                        .then(|| format!("timeout: {}", format_duration(*timeout_seconds))),
                ];
                self.bare_with_options(indent, "restart", &options);
            }
            AutomationAction::Backup { contents, when_running, .. } => {
                let when = (*when_running != BACKUP_WHEN_RUNNING)
                    .then(|| format!("when_running: {}", name_of(when_running)));
                if *contents == default_backup_contents() {
                    self.bare_with_options(indent, "backup", &[when]);
                } else {
                    let names: Vec<String> = contents.iter().map(name_of).collect();
                    self.line(indent, &format!("- backup: [{}]", names.join(", ")));
                    if let Some(when) = when {
                        self.line(inner, &when);
                    }
                }
            }
            AutomationAction::Notify { title, message, .. } => {
                self.dash_text(indent, "notify", title);
                if !message.is_empty() {
                    self.key_text(inner, "message", message);
                }
            }
            AutomationAction::Listen {
                matcher,
                timeout_seconds,
                on_match,
                on_timeout,
                ..
            } => {
                let only_event = matcher.players.is_empty()
                    && matcher.keyword.is_empty()
                    && matcher.prefix_pattern.is_empty()
                    && matcher.body_pattern.is_empty();
                if only_event {
                    self.line(indent, &format!("- listen: {}", name_of(&matcher.event)));
                } else {
                    self.line(indent, "- listen:");
                    self.event_block(inner + 2, matcher);
                }
                if *timeout_seconds != LISTEN_TIMEOUT {
                    self.line(inner, &format!("timeout: {}", format_duration(*timeout_seconds)));
                }
                self.branch(inner, "then", on_match);
                self.branch(inner, "on_timeout", on_timeout);
            }
            AutomationAction::RecordStart { .. } => self.line(indent, &dash("record_start")),
            AutomationAction::RecordStop { .. } => self.line(indent, &dash("record_stop")),
            AutomationAction::End { success, .. } => {
                self.line(
                    indent,
                    &format!("- end: {}", if *success { "success" } else { "failure" }),
                );
            }
            AutomationAction::If { condition, on_true, on_false, .. } => {
                self.line(
                    indent,
                    &format!("- if: {}", quote(&condition_text::format_inline(condition))),
                );
                self.branch(inner, "then", on_true);
                self.branch(inner, "else", on_false);
            }
            AutomationAction::Loop {
                times,
                variable,
                exit,
                body,
                on_exit_unmet,
                ..
            } => {
                self.dash_text(indent, "loop", times);
                if variable != LOOP_VARIABLE {
                    self.key_text(inner, "as", variable);
                }
                if let Some(exit) = exit {
                    self.line(
                        inner,
                        &format!(
                            "until: {}",
                            quote(&condition_text::format_inline(&exit.condition))
                        ),
                    );
                    if exit.check == ExitCheck::AfterRound {
                        self.line(inner, "check: after");
                    }
                }
                self.branch(inner, "do", body);
                self.branch(inner, "else", on_exit_unmet);
            }
            AutomationAction::SetVariable { name, value, .. } => {
                self.dash_text(indent, "set", name);
                self.key_text(inner, "to", value);
            }
            AutomationAction::Break { .. } => self.line(indent, &dash("break")),
            AutomationAction::Continue { .. } => self.line(indent, &dash("continue")),
        }
    }

    /// `- 类型: '主参数'`（多行用块文字）。
    fn dash_text(&mut self, indent: usize, kind: &str, value: &str) {
        self.0.push_str(&" ".repeat(indent));
        self.0.push_str("- ");
        let mut rest = Writer::default();
        rest.key_text(0, kind, value);
        let mut lines = rest.0.lines();
        if let Some(first) = lines.next() {
            self.0.push_str(first);
            self.0.push('\n');
        }
        for line in lines {
            if line.is_empty() {
                self.0.push('\n');
            } else {
                self.line(indent + 2, line);
            }
        }
    }

    /// 没有主参数的步骤：没选项时只写名字，有选项时写 `- 类型:` 再并列选项。
    fn bare_with_options(&mut self, indent: usize, kind: &str, options: &[Option<String>]) {
        let written: Vec<&String> = options.iter().flatten().collect();
        if written.is_empty() {
            self.line(indent, &format!("- {kind}"));
            return;
        }
        self.line(indent, &format!("- {kind}:"));
        for option in written {
            self.line(indent + 2, option);
        }
    }

    fn branch(&mut self, indent: usize, key: &str, actions: &[AutomationAction]) {
        if actions.is_empty() {
            return;
        }
        self.line(indent, &format!("{key}:"));
        self.steps(indent + 2, actions);
    }

    fn settings(&mut self, settings: &AutomationSettings) {
        let defaults = AutomationSettings::default();
        let mut lines = Vec::new();
        if settings.when_running != defaults.when_running {
            lines.push(format!("when_running: {}", name_of(&settings.when_running)));
        }
        if settings.queue_limit != defaults.queue_limit {
            lines.push(format!("queue_limit: {}", settings.queue_limit));
        }
        if settings.rate_limit_per_minute != defaults.rate_limit_per_minute {
            lines.push(format!("rate_limit_per_minute: {}", settings.rate_limit_per_minute));
        }
        if settings.skip_notice != defaults.skip_notice {
            lines.push(format!("skip_notice: {}", name_of(&settings.skip_notice)));
        }
        if settings.failure_notice != defaults.failure_notice {
            lines.push(format!("failure_notice: {}", name_of(&settings.failure_notice)));
        }
        if settings.catch_up != defaults.catch_up {
            lines.push(format!("catch_up: {}", settings.catch_up));
        }
        if settings.catch_up_limit != defaults.catch_up_limit {
            lines.push(format!("catch_up_limit: {}", settings.catch_up_limit));
        }
        if settings.max_depth != defaults.max_depth {
            lines.push(format!("max_depth: {}", settings.max_depth));
        }
        if settings.listen_max_seconds != defaults.listen_max_seconds {
            lines.push(format!("listen_max: {}", format_duration(settings.listen_max_seconds)));
        }
        if let Some(keep) = settings.keep_runs {
            lines.push(format!("keep_runs: {keep}"));
        }
        if let Some(max) = settings.max_runs {
            lines.push(format!("max_runs: {max}"));
        }
        if lines.is_empty() {
            return;
        }
        self.line(0, "settings:");
        for line in lines {
            self.line(2, &line);
        }
    }
}

/// 单行文字一律加单引号（`'` 写成 `''`）；有控制字符的用双引号转义。
fn quote(value: &str) -> String {
    if value.chars().any(|c| c.is_control()) {
        let mut out = String::from("\"");
        for c in value.chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\t' => out.push_str("\\t"),
                '\r' => out.push_str("\\r"),
                c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
                c => out.push(c),
            }
        }
        out.push('"');
        return out;
    }
    format!("'{}'", value.replace('\'', "''"))
}

/// 多行文字能不能写成块文字（`|-` / `|`），能的话给出标记和各行。
/// 首行以空白开头、含 `\r` 或其他控制字符、结尾多个换行的，用双引号。
fn block_text(value: &str) -> Option<(&'static str, Vec<&str>)> {
    if !value.contains('\n') || value.starts_with([' ', '\t', '\n']) {
        return None;
    }
    if value
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return None;
    }
    let (body, indicator) = match value.strip_suffix('\n') {
        Some(body) if !body.ends_with('\n') => (body, "|"),
        Some(_) => return None,
        None => (value, "|-"),
    };
    Some((indicator, body.split('\n').collect()))
}

#[cfg(test)]
mod tests {
    use sealantern_contract::automation::{
        CompareOp, Condition, ConditionItem, ConditionJoin, SkipNotice,
    };

    use super::*;

    fn created() -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339("2026-12-16T18:30:00+08:00").unwrap()
    }

    fn condition(left: &str, op: CompareOp, right: &str) -> ConditionGroup {
        ConditionGroup {
            join: ConditionJoin::All,
            items: vec![ConditionItem::Condition(Condition {
                left: left.into(),
                op,
                right: right.into(),
            })],
        }
    }

    /// 每种步骤都有、选项有默认也有非默认的任务。
    fn everything() -> AutomationTaskEntry {
        let id = String::new;
        let mut actions = vec![
            AutomationAction::Command {
                id: id(),
                text: "say hi".into(),
                when_unmet: WhenUnmet::Fail,
            },
            AutomationAction::Command {
                id: id(),
                text: "say 'a'\nsay b\n".into(),
                when_unmet: WhenUnmet::Skip,
            },
            AutomationAction::Wait { id: id(), seconds: 90 },
            AutomationAction::Start {
                id: id(),
                wait_ready: true,
                timeout_seconds: 300,
                when_unmet: WhenUnmet::Skip,
            },
            AutomationAction::Start {
                id: id(),
                wait_ready: false,
                timeout_seconds: 60,
                when_unmet: WhenUnmet::Fail,
            },
            AutomationAction::Stop {
                id: id(),
                force_after_seconds: Some(120),
                when_unmet: WhenUnmet::Skip,
            },
            AutomationAction::Stop {
                id: id(),
                force_after_seconds: None,
                when_unmet: WhenUnmet::Fail,
            },
            AutomationAction::Restart {
                id: id(),
                wait_ready: false,
                timeout_seconds: 3600,
            },
            AutomationAction::Backup {
                id: id(),
                contents: default_backup_contents(),
                when_running: BackupWhenRunning::Skip,
            },
            AutomationAction::Backup {
                id: id(),
                contents: vec![BackupContentType::World],
                when_running: BackupWhenRunning::StopAndResume,
            },
            AutomationAction::Notify {
                id: id(),
                title: "标题".into(),
                message: "正文 {player}".into(),
            },
            AutomationAction::Listen {
                id: id(),
                matcher: EventMatcher {
                    event: AutomationEventKind::PlayerChat,
                    players: vec!["Steve".into(), "it's".into()],
                    keyword: "签到".into(),
                    prefix_pattern: String::new(),
                    body_pattern: String::new(),
                },
                timeout_seconds: 10,
                on_match: vec![AutomationAction::RecordStart { id: id() }],
                on_timeout: vec![AutomationAction::RecordStop { id: id() }],
            },
            AutomationAction::Listen {
                id: id(),
                matcher: EventMatcher {
                    event: AutomationEventKind::Custom,
                    players: Vec::new(),
                    keyword: String::new(),
                    prefix_pattern: r"^\[(?<time>[^\]]+)\] ".into(),
                    body_pattern: "joined".into(),
                },
                timeout_seconds: 30,
                on_match: Vec::new(),
                on_timeout: Vec::new(),
            },
            AutomationAction::If {
                id: id(),
                condition: condition("{n}", CompareOp::Gt, "1"),
                on_true: vec![AutomationAction::End { id: id(), success: true }],
                on_false: vec![AutomationAction::End { id: id(), success: false }],
            },
            AutomationAction::Loop {
                id: id(),
                times: "{= {n} * 2}".into(),
                variable: "round".into(),
                exit: Some(LoopExit {
                    check: ExitCheck::AfterRound,
                    condition: condition("{round}", CompareOp::Ge, "3"),
                }),
                body: vec![
                    AutomationAction::SetVariable {
                        id: id(),
                        name: "total".into(),
                        value: "{= {total} + 1}".into(),
                    },
                    AutomationAction::Break { id: id() },
                    AutomationAction::Continue { id: id() },
                ],
                on_exit_unmet: vec![AutomationAction::Wait { id: id(), seconds: 5 }],
            },
            AutomationAction::Loop {
                id: id(),
                times: "3".into(),
                variable: "i".into(),
                exit: None,
                body: Vec::new(),
                on_exit_unmet: Vec::new(),
            },
        ];
        renumber_ids(&mut actions);
        AutomationTaskEntry {
            id: "ea84b69a-b6b3-4237-a6b2-4d90a4c23cc5".into(),
            name: "每日 'backup'".into(),
            icon: Some("archive".into()),
            icon_color: Some("blue".into()),
            enabled: false,
            trigger: AutomationTrigger::Schedule { cron_expression: "0 0 4 * * *".into() },
            actions,
            settings: AutomationSettings {
                when_running: WhenRunning::Queue,
                queue_limit: 3,
                skip_notice: SkipNotice::System,
                failure_notice: FailureNotice::Off,
                catch_up: true,
                listen_max_seconds: 600,
                keep_runs: Some(50),
                max_runs: Some(10),
                ..AutomationSettings::default()
            },
        }
    }

    #[test]
    fn step_positions_follow_the_editor_numbering() {
        // 编号：开始 1、循环 2、等待 3、里层循环 4、say 5、后来 6；判断 7（成立 8，不成立 9）
        let text = "\
version: 1
id: t
name: x
trigger:
  schedule: '0 0 4 * * *'
steps:
  - command: 'say 开始'
  - loop: '3'
    do:
      - wait: 1m
      - loop: '500'
        do:
          - command: 'say hi'
  - command: 'say 后来'
  - if: '{x} == 1'
    # 文件里先写了 else：编号照样是成立分支在前
    else:
      - command: 'say 不成立'
    then:
      - command: 'say 成立'
";
        let line = |step| step_position(text, step).map(|(line, _)| line);
        assert_eq!(line(1), Some(7));
        assert_eq!(line(2), Some(8));
        assert_eq!(line(4), Some(11));
        assert_eq!(step_position(text, 4), Some((11, 9)));
        assert_eq!(line(5), Some(13));
        assert_eq!(line(6), Some(14));
        assert_eq!(line(7), Some(15));
        assert_eq!(line(8), Some(20));
        assert_eq!(line(9), Some(18));
        assert_eq!(line(10), None);
        assert_eq!(step_position("steps: [", 1), None);
    }

    #[test]
    fn every_step_round_trips() {
        let entry = everything();
        let text = write(&entry, created());
        if std::env::var("PRINT_SAMPLE").is_ok() {
            println!("{text}");
        }
        let document = parse(&text).unwrap_or_else(|error| panic!("{error}\n{text}"));
        assert_eq!(document.entry, entry, "{text}");
        assert_eq!(document.created, Some(created()));
        // 写出来的东西再写一遍一样
        assert_eq!(write(&document.entry, created()), text);
    }

    #[test]
    fn event_triggers_round_trip() {
        let mut entry = everything();
        entry.trigger = AutomationTrigger::Event(EventMatcher {
            event: AutomationEventKind::PlayerJoin,
            players: vec!["Alex".into()],
            keyword: String::new(),
            prefix_pattern: String::new(),
            body_pattern: String::new(),
        });
        let text = write(&entry, created());
        assert_eq!(parse(&text).unwrap().entry, entry);
    }

    #[test]
    fn defaults_are_not_written() {
        let mut actions = vec![
            AutomationAction::Start {
                id: String::new(),
                wait_ready: true,
                timeout_seconds: 300,
                when_unmet: WhenUnmet::Skip,
            },
            AutomationAction::Stop {
                id: String::new(),
                force_after_seconds: Some(120),
                when_unmet: WhenUnmet::Skip,
            },
            AutomationAction::Backup {
                id: String::new(),
                contents: default_backup_contents(),
                when_running: BackupWhenRunning::Skip,
            },
            AutomationAction::Wait { id: String::new(), seconds: 60 },
        ];
        renumber_ids(&mut actions);
        let entry = AutomationTaskEntry {
            id: "daily-backup".into(),
            name: "备份".into(),
            icon: None,
            icon_color: None,
            enabled: true,
            trigger: AutomationTrigger::Schedule { cron_expression: "0 0 4 * * *".into() },
            actions,
            settings: AutomationSettings::default(),
        };
        let text = write(&entry, created());
        assert_eq!(
            text,
            "version: 1\nid: daily-backup\nname: '备份'\ncreated: 2026-12-16T18:30:00+08:00\n\
             trigger:\n  schedule: '0 0 4 * * *'\nsteps:\n  - start\n  - stop\n  - backup\n  - wait: 1m\n"
        );
        assert_eq!(parse(&text).unwrap().entry, entry);
    }

    #[test]
    fn hand_written_files_are_accepted() {
        let text = "\u{feff}version: 1\r\nid: welcome\r\nname: 欢迎\r\ntrigger:\r\n  event: player_join\r\n\
                    steps:\r\n  - command: say hi {player}\r\n  - stop:\r\n    force_after: 1h30m\r\n  - loop: 3\r\n    do:\r\n      - wait: 2s\r\n";
        let document = parse(text).unwrap();
        assert_eq!(document.entry.id, "welcome");
        assert_eq!(document.created, None);
        assert!(document.entry.enabled);
        let AutomationAction::Stop { force_after_seconds, .. } = &document.entry.actions[1] else {
            panic!("expected stop");
        };
        assert_eq!(*force_after_seconds, Some(5400));
        assert_eq!(document.entry.actions[2].id(), "3");
        let AutomationAction::Loop { body, .. } = &document.entry.actions[2] else {
            panic!("expected loop");
        };
        assert_eq!(body[0].id(), "3.do.1");
    }

    /// 行、列、代码、参数。
    type Problem = (Option<u32>, Option<u32>, String, Vec<(String, String)>);

    fn problem(text: &str) -> Problem {
        let error = parse(text).unwrap_err();
        (
            error.line,
            error.column,
            error.message.code,
            error.message.params.into_iter().collect(),
        )
    }

    const HEAD: &str = "version: 1\nid: t\nname: x\ntrigger:\n  schedule: '0 0 4 * * *'\n";

    #[test]
    fn problems_point_at_the_place() {
        let text =
            format!("{HEAD}steps:\n  - wait: 5s\n  - if: 'a == 1'\n    then:\n      - bogus: 3\n");
        let (line, column, code, params) = problem(&text);
        assert_eq!((line, column, code.as_str()), (Some(10), Some(9), "file_unknown_key"));
        assert_eq!(params, vec![("key".to_owned(), "bogus".to_owned())]);

        let text = format!("{HEAD}steps:\n  - wait: 5\n");
        assert_eq!(problem(&text).2, "file_duration_unit");
        let text = format!("{HEAD}steps:\n  - command: hi\n    timeout: 5s\n");
        assert_eq!(problem(&text).2, "file_option_not_for_step");
        let text = format!("{HEAD}steps:\n  - command: hi\n    wait: 5s\n");
        assert_eq!(problem(&text).2, "file_two_steps");
        let text = format!("{HEAD}steps:\n  - fly\n");
        assert_eq!(problem(&text).2, "file_unknown_step");
        let text = format!("{HEAD}steps:\n  - end\n");
        assert_eq!(problem(&text).2, "file_step_needs_value");
        let text = format!("{HEAD}steps:\n  - if: 'a = 1'\n");
        let (_, _, code, params) = problem(&text);
        assert_eq!(code, "file_bad_condition");
        assert!(params.contains(&("code".to_owned(), "single_equals".to_owned())));
        let text = format!("{HEAD}steps:\n  - listen: {{event: player_join, keyword: hi}}\n");
        assert_eq!(problem(&text).2, "file_option_not_for_event");
        let text = format!("{HEAD}steps: []\nextra: 1\n");
        assert_eq!(problem(&text).2, "file_unknown_key");
        let text = format!("{HEAD}steps: []\nsettings:\n  when_running: sometimes\n");
        assert_eq!(problem(&text).2, "file_bad_value");
        let text = "version: 1\nid: t\nname: x\nsteps: []\n";
        assert_eq!(problem(text).3, vec![("key".to_owned(), "trigger".to_owned())]);
        let text = format!("{HEAD}steps: [\n");
        assert_eq!(problem(&text).2, "file_syntax");
        let text = format!("{HEAD}steps: []\nname: y\n");
        assert_eq!(problem(&text).2, "file_syntax", "duplicate keys");
        assert_eq!(
            problem("version: 1\nid: 'a b'\nname: x\ntrigger: {schedule: x}\nsteps: []\n").2,
            "file_bad_id"
        );
    }

    #[test]
    fn versions_and_plugins_are_reported() {
        assert_eq!(problem("version: 2\nfuture: true\n").2, "file_too_new");
        assert_eq!(problem("id: t\n").3, vec![("key".to_owned(), "version".to_owned())]);
        let text = format!("{HEAD}steps:\n  - example.plugin/teleport: spawn\n");
        let (_, _, code, params) = problem(&text);
        assert_eq!(code, "file_plugin_required");
        assert_eq!(params, vec![("plugin".to_owned(), "example.plugin".to_owned())]);
        let text = format!("{HEAD}steps:\n  - command: hi\n    example.audit/log: true\n");
        assert_eq!(problem(&text).2, "file_plugin_required");
        let text = format!("{HEAD}steps:\n  - command: hi\n    /log: true\n");
        assert_eq!(problem(&text).2, "file_plugin_shorthand");
        let text =
            "version: 1\nid: t\nname: x\ntrigger:\n  event: example.plugin/boss\nsteps: []\n";
        assert_eq!(problem(text).2, "file_plugin_required");
    }

    #[test]
    fn anchors_are_rejected() {
        let text = format!("{HEAD}steps:\n  - &notice\n    command: hi\n  - *notice\n");
        let (line, column, code, _) = problem(&text);
        assert_eq!((line, column, code.as_str()), (Some(7), Some(5), "file_anchor"));
        let text = format!("{HEAD}settings:\n  <<: {{queue_limit: 3}}\nsteps: []\n");
        assert_eq!(problem(&text).2, "file_anchor");
        // 普通文字、引号和块文字里的 * & 不算
        let text = format!(
            "{HEAD}steps:\n  - command: say a*b & c\n  - command: '*bold*'\n  - command: |\n      *star\n      &amp\n"
        );
        assert!(parse(&text).is_ok(), "{:?}", parse(&text));
        assert!(parse(&format!("{HEAD}steps: []\n---\n{HEAD}steps: []\n")).is_err());
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("1h30m"), Some(5400));
        assert_eq!(parse_duration("45s"), Some(45));
        assert_eq!(parse_duration("2m5s"), Some(125));
        assert_eq!(parse_duration("5"), None);
        assert_eq!(parse_duration("5m1h"), None);
        assert_eq!(parse_duration("1x"), None);
        assert_eq!(format_duration(5400), "1h30m");
        assert_eq!(format_duration(61), "1m1s");
        assert_eq!(format_duration(0), "0s");
    }

    #[test]
    fn settings_file_round_trips() {
        let settings = AutomationFileSettings {
            log_prefix: Some(r"^\[\d+:\d+:\d+ INFO\]: ".into()),
            detected_format: Some(DetectedFormat {
                family: "bukkit".into(),
                file: "server.jar".into(),
                size: 123,
                modified: 1_700_000_000,
            }),
        };
        assert_eq!(parse_settings(&write_settings(&settings)).unwrap(), settings);
        assert_eq!(parse_settings("version: 1\n").unwrap(), AutomationFileSettings::default());
        assert_eq!(
            parse_settings("version: 1\nprefix: x\n")
                .unwrap_err()
                .message
                .code,
            "file_unknown_key"
        );
    }

    #[test]
    fn broken_files_still_show_their_identity() {
        assert_eq!(
            lenient_identity("version: 1\nid: daily-backup\nname: '每日备份'\nsteps: [\n"),
            (Some("daily-backup".to_owned()), Some("每日备份".to_owned()))
        );
        assert_eq!(lenient_identity("garbage"), (None, None));
    }
}
