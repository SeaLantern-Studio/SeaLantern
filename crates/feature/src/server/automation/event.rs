//! 从控制台日志和进程状态里认出自动任务的事件。
//!
//! 日志的前缀（时间、线程、级别等）各个核心都不一样，管理员也能改日志配置，
//! 所以要先认出这台服务器的日志格式（[`LogFormat`]），再把前缀和正文分开：
//!
//! 1. 按核心类型内置已知格式；
//! 2. 服务器启动完成后发一条 `list`，用它的回应校准这次运行实际的格式；
//! 3. 都认不出时宁可不触发：前缀对不上的行，内置事件一律不匹配。
//!
//! 内置事件从正文开头匹配。自定义规则匹配去掉前缀后的正文；认不出格式时匹配整行，
//! 不依赖格式识别。

use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::Regex;
use sealantern_contract::automation::{
    AutomationEventKind, EventMatcher, LogFormatStatus, PatternSegment, PatternSegmentKind,
    PatternTest, PatternTestLine,
};

/// 事件带出的变量，在命令里用 `{名字}` 引用。
pub type EventVariables = BTreeMap<String, String>;

/// 认出的一个事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedEvent {
    pub kind: AutomationEventKind,
    pub variables: EventVariables,
}

static ANSI: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]").expect("ansi pattern"));
/// 不依赖格式识别的粗略前缀：开头连续的 `[...]` 和随后的冒号。
static GENERIC_PREFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\[[^\]]*\]\s*(\[[^\]]*\]\s*)*:?\s*").expect("prefix pattern"));
/// `list` 的回应：新版 `There are 0 of a max of 20 players online`，旧版 `There are 0/20 players online`。
static LIST_RESPONSE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"There are \d+(?: of a max(?: of)? \d+| ?/ ?\d+) players online")
        .expect("list response pattern")
});

/// Bukkit 系（Paper、Spigot 及混合核心）控制台：`[12:00:00 INFO]: `。
const BUKKIT_PREFIX: &str = r"^\[[^\]]*\]: ";
/// 原版：`[12:00:00] [Server thread/INFO]: `。
const VANILLA_PREFIX: &str = r"^\[[^\]]*\] \[[^\]]*\]: ";
/// Forge、NeoForge：`[12:00:00] [Server thread/INFO] [minecraft/DedicatedServer/]: `。
const FORGE_PREFIX: &str = r"^\[[^\]]*\] \[[^\]]*\] \[[^\]]*\]: ";
/// Fabric、Quilt：`[12:00:00] [Server thread/INFO] (Minecraft) `。
const FABRIC_PREFIX: &str = r"^\[[^\]]*\] \[[^\]]*\] \([^)]*\) ";

/// 混合核心（Forge/Fabric 加 Bukkit），控制台用 Bukkit 的格式。
const HYBRID_CORES: &[&str] = &[
    "arclight",
    "mohist",
    "youer",
    "magma",
    "banner",
    "catserver",
    "ketting",
    "crucible",
];
const BUKKIT_CORES: &[&str] = &[
    "paper",
    "purpur",
    "spigot",
    "folia",
    "leaves",
    "leaf",
    "pufferfish",
    "divinemc",
    "aspaper",
    "canvas",
    "pluto",
    "craftbukkit",
    "bukkit",
];
const VANILLA_CORES: &[&str] = &["vanilla", "spongevanilla"];
const FORGE_CORES: &[&str] = &["forge", "neoforge"];
const FABRIC_CORES: &[&str] = &["fabric", "quilt", "legacy-fabric"];

/// 一台服务器的日志格式：用来把前缀和正文分开。
#[derive(Debug, Clone)]
pub struct LogFormat {
    prefix: Regex,
    status: LogFormatStatus,
}

impl LogFormat {
    /// 按核心类型取内置格式；代理端和不认识的核心没有。
    pub fn for_core(core_type: &str) -> Option<Self> {
        let key = core_type.trim().to_ascii_lowercase();
        let is = |names: &[&str]| {
            names
                .iter()
                .any(|name| key == *name || key.starts_with(&format!("{name}-")))
        };
        let prefix = if HYBRID_CORES.iter().any(|name| key.contains(name)) || is(BUKKIT_CORES) {
            BUKKIT_PREFIX
        } else if is(VANILLA_CORES) {
            VANILLA_PREFIX
        } else if is(FORGE_CORES) {
            FORGE_PREFIX
        } else if is(FABRIC_CORES) {
            FABRIC_PREFIX
        } else {
            return None;
        };
        Some(Self {
            prefix: Regex::new(prefix).expect("built-in log prefix"),
            status: LogFormatStatus::Core,
        })
    }

    /// 用 `list` 的回应校准：回应前面的部分就是前缀，方括号、圆括号里的内容和数字
    /// 当作可变部分。不是 `list` 回应，或者前缀里有 `<`（聊天里伪造的）时返回 `None`。
    pub fn calibrate(line: &str) -> Option<Self> {
        let plain = strip_ansi(line);
        let found = LIST_RESPONSE.find(&plain)?;
        let prefix = &plain[..found.start()];
        if prefix.contains('<') {
            return None;
        }
        let prefix = Regex::new(&generalize(prefix)).ok()?;
        Some(Self {
            prefix,
            status: LogFormatStatus::Calibrated,
        })
    }

    pub fn status(&self) -> LogFormatStatus {
        self.status
    }

    /// 前缀的正则表达式（前端测试匹配时用同一个）。
    pub fn prefix_pattern(&self) -> &str {
        self.prefix.as_str()
    }

    /// 去掉颜色码之后的一行的正文；前缀对不上时为 `None`。
    pub fn body<'a>(&self, plain: &'a str) -> Option<&'a str> {
        self.prefix
            .find(plain)
            .filter(|found| found.start() == 0)
            .map(|found| &plain[found.end()..])
    }
}

/// 把一段实际的前缀泛化成正则：括号里的内容、数字、字母都当作可变部分。
fn generalize(prefix: &str) -> String {
    let mut pattern = String::from("^");
    let chars: Vec<char> = prefix.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        let current = chars[index];
        let close = match current {
            '[' => Some(']'),
            '(' => Some(')'),
            _ => None,
        };
        if let Some(close) = close
            && let Some(offset) = chars[index + 1..].iter().position(|c| *c == close)
        {
            pattern.push_str(if current == '[' {
                r"\[[^\]]*\]"
            } else {
                r"\([^)]*\)"
            });
            index += offset + 2;
            continue;
        }
        let run = chars[index..]
            .iter()
            .take_while(|c| kind_of(**c) == kind_of(current))
            .count();
        match kind_of(current) {
            CharKind::Digit => pattern.push_str(r"\d+"),
            CharKind::Word => pattern.push_str(r"\w+"),
            CharKind::Space => pattern.push_str(r"\s+"),
            CharKind::Other => {
                let text: String = chars[index..index + run].iter().collect();
                pattern.push_str(&regex::escape(&text));
            }
        }
        index += run;
    }
    pattern
}

#[derive(PartialEq, Eq)]
enum CharKind {
    Digit,
    Word,
    Space,
    Other,
}

fn kind_of(c: char) -> CharKind {
    if c.is_ascii_digit() {
        CharKind::Digit
    } else if c.is_alphabetic() || c == '_' {
        CharKind::Word
    } else if c.is_whitespace() {
        CharKind::Space
    } else {
        CharKind::Other
    }
}

/// 去掉颜色码和行尾空白。
pub fn strip_ansi(line: &str) -> String {
    ANSI.replace_all(line, "").trim_end().to_owned()
}

/// 不依赖格式识别、粗略去掉前缀后的正文。只用于不会触发任务的判断（如游戏内 `/stop`）。
pub fn generic_body(line: &str) -> String {
    GENERIC_PREFIX.replace(&strip_ansi(line), "").into_owned()
}

/// 启动完成那一行。认得出格式时按正文开头判断；认不出时退回到整行里找
/// `Done (…)!`，只用于等待启动完成，不用于触发事件。
pub fn is_ready_line(line: &str, format: Option<&LogFormat>) -> bool {
    match format {
        Some(_) => ParsedLine::new(line, format)
            .event
            .is_some_and(|event| event.kind == AutomationEventKind::ServerReady),
        None => {
            let plain = strip_ansi(line);
            plain
                .find("Done (")
                .is_some_and(|start| plain[start..].contains(")!"))
        }
    }
}

struct BuiltIn {
    kind: AutomationEventKind,
    pattern: Regex,
    /// 按分组顺序的变量名。
    names: &'static [&'static str],
}

static BUILT_INS: LazyLock<Vec<BuiltIn>> = LazyLock::new(|| {
    let rule = |kind, pattern: &str, names| BuiltIn {
        kind,
        pattern: Regex::new(pattern).expect("built-in event pattern"),
        names,
    };
    vec![
        rule(
            AutomationEventKind::PlayerChat,
            r"^(?:\[Not Secure\] )?<([^<>\s]+)> (.*)$",
            &["player", "message"],
        ),
        rule(AutomationEventKind::PlayerJoin, r"^([^\s\[\]<>]+) joined the game", &["player"]),
        rule(AutomationEventKind::PlayerLeave, r"^([^\s\[\]<>]+) left the game", &["player"]),
        rule(
            AutomationEventKind::PlayerLogin,
            r"^([^\s\[\]<>]+)\[/?(.*?)(?::\d+)?\] logged in with entity id",
            &["player", "ip"],
        ),
        rule(
            AutomationEventKind::PlayerAdvancement,
            r"^([^\s\[\]<>]+) has (?:made the advancement|completed the challenge|reached the goal) \[(.+)\]$",
            &["player", "advancement"],
        ),
        rule(AutomationEventKind::ServerReady, r#"^Done \(([\d.,]+)s\)!"#, &["seconds"]),
        rule(
            AutomationEventKind::ServerLag,
            r"^Can't keep up! Is the server overloaded\? Running (\d+)ms or (\d+) ticks behind",
            &["ms", "ticks"],
        ),
    ]
});

/// 认出正文对应的内置日志事件。
pub fn detect_log_event(body: &str) -> Option<DetectedEvent> {
    BUILT_INS.iter().find_map(|rule| {
        let captures = rule.pattern.captures(body)?;
        let variables = rule
            .names
            .iter()
            .enumerate()
            .map(|(index, name)| {
                let value = captures.get(index + 1).map_or("", |m| m.as_str());
                ((*name).to_owned(), value.to_owned())
            })
            .collect();
        Some(DetectedEvent { kind: rule.kind, variables })
    })
}

/// 直接读进程状态得到的事件。
pub fn is_state_event(kind: AutomationEventKind) -> bool {
    matches!(
        kind,
        AutomationEventKind::ServerStarted
            | AutomationEventKind::ServerStopped
            | AutomationEventKind::ServerCrashed
    )
}

fn is_player_event(kind: AutomationEventKind) -> bool {
    matches!(
        kind,
        AutomationEventKind::PlayerJoin
            | AutomationEventKind::PlayerLeave
            | AutomationEventKind::PlayerLogin
            | AutomationEventKind::PlayerChat
            | AutomationEventKind::PlayerAdvancement
    )
}

/// 编译好的匹配条件。
#[derive(Debug, Clone)]
pub struct CompiledMatcher {
    event: AutomationEventKind,
    /// 小写的玩家名，空表示所有玩家。
    players: Vec<String>,
    /// 小写的聊天关键词，空表示任意消息。
    keyword: String,
    pattern: Option<Regex>,
}

/// 一行日志：正文和认出的内置事件，同一行给多个条件匹配时只算一次。
#[derive(Debug, Clone)]
pub struct ParsedLine {
    /// 自定义规则匹配的文字：认得出前缀时是正文，否则是整行（去掉颜色码）。
    pub body: String,
    /// 内置事件；前缀对不上（或认不出格式）时为空。
    pub event: Option<DetectedEvent>,
}

impl ParsedLine {
    pub fn new(line: &str, format: Option<&LogFormat>) -> Self {
        let plain = strip_ansi(line);
        let body = format
            .and_then(|format| format.body(&plain))
            .map(str::to_owned);
        let event = body.as_deref().and_then(detect_log_event);
        Self { body: body.unwrap_or(plain), event }
    }
}

impl CompiledMatcher {
    /// 自定义规则编译不了时返回 `None`（保存时已校验，这里只防外部改坏的 sl.json）。
    pub fn new(matcher: &EventMatcher) -> Option<Self> {
        let pattern = if matcher.event == AutomationEventKind::Custom {
            Some(Regex::new(&matcher.pattern).ok()?)
        } else {
            None
        };
        Some(Self {
            event: matcher.event,
            players: matcher
                .players
                .iter()
                .map(|name| name.trim().to_lowercase())
                .filter(|name| !name.is_empty())
                .collect(),
            keyword: matcher.keyword.trim().to_lowercase(),
            pattern,
        })
    }

    pub fn event(&self) -> AutomationEventKind {
        self.event
    }

    pub fn is_state_event(&self) -> bool {
        is_state_event(self.event)
    }

    /// 匹配一行服务器输出，匹配上时返回变量。
    pub fn match_line(&self, line: &ParsedLine) -> Option<EventVariables> {
        if let Some(pattern) = &self.pattern {
            let captures = pattern.captures(&line.body)?;
            return Some(
                pattern
                    .capture_names()
                    .flatten()
                    .filter_map(|name| {
                        let value = captures.name(name)?;
                        Some((name.to_owned(), value.as_str().to_owned()))
                    })
                    .collect(),
            );
        }
        let event = line
            .event
            .as_ref()
            .filter(|event| event.kind == self.event)?;
        self.accepts(&event.variables)
            .then(|| event.variables.clone())
    }

    /// 匹配一个进程状态事件。
    pub fn match_state(
        &self,
        kind: AutomationEventKind,
        variables: &EventVariables,
    ) -> Option<EventVariables> {
        (self.event == kind && is_state_event(kind)).then(|| variables.clone())
    }

    fn accepts(&self, variables: &EventVariables) -> bool {
        if is_player_event(self.event) && !self.players.is_empty() {
            let player = variables.get("player").map(|name| name.to_lowercase());
            if !player.is_some_and(|player| self.players.contains(&player)) {
                return false;
            }
        }
        if self.event == AutomationEventKind::PlayerChat && !self.keyword.is_empty() {
            let message = variables
                .get("message")
                .map(|message| message.to_lowercase())
                .unwrap_or_default();
            if !message.contains(&self.keyword) {
                return false;
            }
        }
        true
    }
}

/// 变量值里的控制字符（换行、颜色码等）去掉后再填进命令，免得一个变量变出多条命令。
pub fn sanitize(value: &str) -> String {
    value.chars().filter(|c| !c.is_control()).collect()
}

/// 把一行命令里的 `{名字}` 换成变量值（去掉控制字符）；没有这个变量时原样保留。
pub fn substitute(text: &str, variables: &EventVariables) -> String {
    if variables.is_empty() || !text.contains('{') {
        return text.to_owned();
    }
    let mut result = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('{') {
        result.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('}') {
            Some(end) if variables.contains_key(&after[..end]) => {
                result.push_str(&sanitize(&variables[&after[..end]]));
                rest = &after[end + 1..];
            }
            _ => {
                result.push('{');
                rest = after;
            }
        }
    }
    result.push_str(rest);
    result
}

/// 用执行时相同的引擎和前缀处理测试一条自定义规则：每行拆成前缀、正文、匹配、命名分组几段。
pub fn test_pattern(pattern: &str, lines: &[String], format: Option<&LogFormat>) -> PatternTest {
    let (regex, error) = if pattern.trim().is_empty() {
        (None, None)
    } else {
        match Regex::new(pattern) {
            Ok(regex) => (Some(regex), None),
            Err(error) => (None, Some(error.to_string())),
        }
    };
    let lines = lines
        .iter()
        .map(|line| test_line(&strip_ansi(line), regex.as_ref(), format))
        .collect();
    PatternTest { error, lines }
}

fn segment(text: &str, kind: PatternSegmentKind, group: Option<&str>) -> PatternSegment {
    PatternSegment {
        text: text.to_owned(),
        kind,
        group: group.map(str::to_owned),
    }
}

/// 把 `cursor` 到 `end` 这一段作为一段文字放进去。
fn push_until(
    segments: &mut Vec<PatternSegment>,
    body: &str,
    cursor: &mut usize,
    end: usize,
    kind: PatternSegmentKind,
    group: Option<&str>,
) {
    if end > *cursor {
        segments.push(segment(&body[*cursor..end], kind, group));
        *cursor = end;
    }
}

fn test_line(plain: &str, regex: Option<&Regex>, format: Option<&LogFormat>) -> PatternTestLine {
    let body = format
        .and_then(|format| format.body(plain))
        .unwrap_or(plain);
    let prefix = &plain[..plain.len() - body.len()];
    let mut segments = Vec::new();
    if !prefix.is_empty() {
        segments.push(segment(prefix, PatternSegmentKind::Prefix, None));
    }
    let captures = regex.and_then(|regex| regex.captures(body).map(|captures| (regex, captures)));
    let Some((regex, captures)) = captures else {
        if !body.is_empty() {
            segments.push(segment(body, PatternSegmentKind::Text, None));
        }
        return PatternTestLine { segments, variables: None };
    };
    let whole = captures.get(0).expect("group 0 always exists");
    // 命名分组按出现位置排好，重叠（嵌套）的只取外层
    let mut groups: Vec<(usize, usize, &str)> = regex
        .capture_names()
        .flatten()
        .filter_map(|name| captures.name(name).map(|m| (m.start(), m.end(), name)))
        .filter(|(start, end, _)| start < end)
        .collect();
    groups.sort_by_key(|(start, end, _)| (*start, std::cmp::Reverse(*end)));
    let mut cursor = 0;
    push_until(&mut segments, body, &mut cursor, whole.start(), PatternSegmentKind::Text, None);
    for (start, end, name) in groups {
        if start < cursor {
            continue;
        }
        push_until(&mut segments, body, &mut cursor, start, PatternSegmentKind::Match, None);
        push_until(&mut segments, body, &mut cursor, end, PatternSegmentKind::Group, Some(name));
    }
    push_until(&mut segments, body, &mut cursor, whole.end(), PatternSegmentKind::Match, None);
    push_until(&mut segments, body, &mut cursor, body.len(), PatternSegmentKind::Text, None);
    let variables = regex
        .capture_names()
        .flatten()
        .filter_map(|name| Some((name.to_owned(), captures.name(name)?.as_str().to_owned())))
        .collect();
    PatternTestLine { segments, variables: Some(variables) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matcher(event: AutomationEventKind) -> EventMatcher {
        EventMatcher {
            event,
            players: Vec::new(),
            keyword: String::new(),
            pattern: String::new(),
        }
    }

    fn vars(pairs: &[(&str, &str)]) -> EventVariables {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    fn core(name: &str) -> LogFormat {
        LogFormat::for_core(name).unwrap()
    }

    fn event_of(line: &str, format: &LogFormat) -> Option<(AutomationEventKind, EventVariables)> {
        ParsedLine::new(line, Some(format))
            .event
            .map(|event| (event.kind, event.variables))
    }

    #[test]
    fn core_types_map_to_their_console_format() {
        let body =
            |format: &LogFormat, line: &str| format.body(&strip_ansi(line)).map(str::to_owned);
        let paper = core("paper");
        assert_eq!(
            body(&paper, "\x1b[m\x1b[0m[14:39:25 INFO]: Done (1.930s)!"),
            Some("Done (1.930s)!".into())
        );
        assert_eq!(core("arclight-fabric").status(), LogFormatStatus::Core);
        assert_eq!(body(&core("arclight-fabric"), "[14:39:25 INFO]: Hi"), Some("Hi".into()));
        assert_eq!(
            body(&core("vanilla"), "[20:14:02] [Server thread/INFO]: Steve joined the game"),
            Some("Steve joined the game".into())
        );
        assert_eq!(
            body(
                &core("neoforge"),
                "[20:14:02] [Server thread/INFO] [minecraft/DedicatedServer/]: Hi"
            ),
            Some("Hi".into())
        );
        assert_eq!(
            body(&core("fabric"), "[20:14:02] [Server thread/INFO] (Minecraft) Hi"),
            Some("Hi".into())
        );
        // 前缀对不上的行（比如插件输出的续行）没有正文
        assert_eq!(body(&paper, "    at java.base/Thread.run"), None);
        assert!(LogFormat::for_core("velocity").is_none());
        assert!(LogFormat::for_core("custom-jar").is_none());
    }

    #[test]
    fn list_response_calibrates_the_format() {
        let format = LogFormat::calibrate(
            "\x1b[0m[12:00:00] [Server thread/INFO] [minecraft/DedicatedServer]: There are 0 of a max of 20 players online: ",
        )
        .unwrap();
        assert_eq!(format.status(), LogFormatStatus::Calibrated);
        // 时间、线程名、模块名都当作可变部分
        assert_eq!(
            format.body(
                "[08:30:01] [Async Chat Thread - #0/INFO] [minecraft/MinecraftServer]: <Steve> hi"
            ),
            Some("<Steve> hi")
        );
        assert_eq!(format.body("[08:30:01] [main/INFO]: hi"), None);

        let custom =
            LogFormat::calibrate("2026-12-07 15:03:20 INFO | There are 0/20 players online:")
                .unwrap();
        assert_eq!(
            custom.body("2026-12-07 08:00:01 WARN | Steve joined the game"),
            Some("Steve joined the game")
        );

        // 不是 list 的回应、或者是聊天里伪造的，都不算
        assert!(LogFormat::calibrate("[12:00:00 INFO]: Saved the game").is_none());
        assert!(
            LogFormat::calibrate(
                "[12:00:00 INFO]: <Steve> There are 0 of a max of 20 players online"
            )
            .is_none()
        );
    }

    #[test]
    fn detects_vanilla_events_after_the_prefix() {
        let vanilla = core("vanilla");
        let paper = core("paper");
        assert_eq!(
            event_of("[20:14:02] [Server thread/INFO]: Steve joined the game", &vanilla),
            Some((AutomationEventKind::PlayerJoin, vars(&[("player", "Steve")])))
        );
        assert_eq!(
            event_of("[20:14:02 INFO]: Steve left the game", &paper),
            Some((AutomationEventKind::PlayerLeave, vars(&[("player", "Steve")])))
        );
        assert_eq!(
            event_of(
                "[20:14:02 INFO]: Steve[/127.0.0.1:54321] logged in with entity id 12 at (1.0, 64.0, 2.0)",
                &paper
            ),
            Some((
                AutomationEventKind::PlayerLogin,
                vars(&[("player", "Steve"), ("ip", "127.0.0.1")])
            ))
        );
        assert_eq!(
            event_of(
                "[20:14:30] [Async Chat Thread - #0/INFO]: [Not Secure] <Steve> !在线",
                &vanilla
            ),
            Some((
                AutomationEventKind::PlayerChat,
                vars(&[("player", "Steve"), ("message", "!在线")])
            ))
        );
        assert_eq!(
            event_of(
                "[20:15:11] [Server thread/INFO]: Alex has made the advancement [Stone Age]",
                &vanilla
            ),
            Some((
                AutomationEventKind::PlayerAdvancement,
                vars(&[("player", "Alex"), ("advancement", "Stone Age")])
            ))
        );
        assert_eq!(
            event_of("[14:39:25 INFO]: Done (1.930s)! For help, type \"help\"", &paper),
            Some((AutomationEventKind::ServerReady, vars(&[("seconds", "1.930")])))
        );
        assert_eq!(
            event_of(
                "[20:17:02 WARN]: Can't keep up! Is the server overloaded? Running 2034ms or 40 ticks behind",
                &paper
            ),
            Some((AutomationEventKind::ServerLag, vars(&[("ms", "2034"), ("ticks", "40")])))
        );
        // 聊天里打出同样的文字不算
        assert_eq!(
            event_of("[20:14:30 INFO]: <Steve> Alex joined the game", &paper).map(|(kind, _)| kind),
            Some(AutomationEventKind::PlayerChat)
        );
        assert!(event_of("[20:16:45 INFO]: Saved the game", &paper).is_none());
        // 认不出格式、或前缀对不上时，内置事件不触发
        assert!(
            ParsedLine::new("[20:14:02 INFO]: Steve joined the game", None)
                .event
                .is_none()
        );
        assert!(event_of("Steve joined the game", &paper).is_none());
    }

    #[test]
    fn ready_line_falls_back_to_a_loose_check_without_a_format() {
        let paper = core("paper");
        assert!(is_ready_line("[1 INFO]: Done (3.4s)! For help", Some(&paper)));
        assert!(!is_ready_line("[1 INFO]: <Steve> Done (lol)!", Some(&paper)));
        assert!(is_ready_line("12:00 | Done (3.4s)! For help", None));
        assert!(!is_ready_line("12:00 | Preparing spawn area: 85%", None));
    }

    #[test]
    fn filters_by_player_and_keyword() {
        let paper = core("paper");
        let line = |text: &str| ParsedLine::new(text, Some(&paper));
        let mut chat = matcher(AutomationEventKind::PlayerChat);
        chat.players = vec![" steve ".into()];
        chat.keyword = "!在线".into();
        let chat = CompiledMatcher::new(&chat).unwrap();
        assert!(
            chat.match_line(&line("[1 INFO]: <Steve> 查询 !在线"))
                .is_some()
        );
        assert!(chat.match_line(&line("[1 INFO]: <Alex> !在线")).is_none());
        assert!(chat.match_line(&line("[1 INFO]: <Steve> hello")).is_none());

        let join = CompiledMatcher::new(&matcher(AutomationEventKind::PlayerJoin)).unwrap();
        assert!(
            join.match_line(&line("[1 INFO]: Alex joined the game"))
                .is_some()
        );
        assert!(
            join.match_line(&line("[1 INFO]: Alex left the game"))
                .is_none()
        );
    }

    #[test]
    fn custom_patterns_match_the_body_or_the_whole_line() {
        let paper = core("paper");
        let mut custom = matcher(AutomationEventKind::Custom);
        custom.pattern = r"^(?<player>\w+) issued server command: /(?<cmd>\w+)".into();
        let custom = CompiledMatcher::new(&custom).unwrap();
        assert_eq!(
            custom.match_line(&ParsedLine::new(
                "\x1b[0m[1 INFO]: Steve issued server command: /home",
                Some(&paper)
            )),
            Some(vars(&[("player", "Steve"), ("cmd", "home")]))
        );
        // 认不出格式时匹配整行
        assert_eq!(
            custom.match_line(&ParsedLine::new("Steve issued server command: /spawn", None)),
            Some(vars(&[("player", "Steve"), ("cmd", "spawn")]))
        );
        assert!(
            custom
                .match_line(&ParsedLine::new("[1 INFO]: nothing", Some(&paper)))
                .is_none()
        );

        let mut broken = matcher(AutomationEventKind::Custom);
        broken.pattern = "(".into();
        assert!(CompiledMatcher::new(&broken).is_none());
    }

    #[test]
    fn state_events_only_match_their_kind() {
        let crashed = CompiledMatcher::new(&matcher(AutomationEventKind::ServerCrashed)).unwrap();
        let code = vars(&[("exit_code", "1")]);
        assert_eq!(
            crashed.match_state(AutomationEventKind::ServerCrashed, &code),
            Some(code.clone())
        );
        assert!(
            crashed
                .match_state(AutomationEventKind::ServerStopped, &code)
                .is_none()
        );
        assert!(
            crashed
                .match_line(&ParsedLine::new("[1 INFO]: Stopping server", Some(&core("paper"))))
                .is_none()
        );
    }

    #[test]
    fn substitutes_known_variables_without_control_characters() {
        let variables = vars(&[("player", "Steve"), ("message", "{x}\nop Steve\r\x1b[0m")]);
        assert_eq!(
            substitute("say 欢迎 {player}，你说 {message} {unknown} {", &variables),
            "say 欢迎 Steve，你说 {x}op Steve[0m {unknown} {"
        );
        assert_eq!(substitute("say {player}{player}", &variables), "say SteveSteve");
    }

    #[test]
    fn generic_body_only_strips_bracket_prefixes() {
        assert_eq!(generic_body("\x1b[0m[1 INFO]: Stopping the server"), "Stopping the server");
        assert_eq!(
            generic_body("[1 INFO]: <Steve> Stopping the server"),
            "<Steve> Stopping the server"
        );
    }

    #[test]
    fn pattern_test_splits_lines_like_the_runtime() {
        let paper = core("paper");
        let lines = vec![
            "\x1b[0m[16:28:22 INFO]: There are 3 of a max of 20 players online: a, b, c".to_owned(),
            "[16:28:23 INFO]: <Steve> There are 9 of".to_owned(),
            "no prefix here".to_owned(),
        ];
        let result = test_pattern(r"^There are (?<n>\d+) of", &lines, Some(&paper));
        assert_eq!(result.error, None);
        let first = &result.lines[0];
        let parts: Vec<(&str, PatternSegmentKind, Option<&str>)> = first
            .segments
            .iter()
            .map(|s| (s.text.as_str(), s.kind, s.group.as_deref()))
            .collect();
        assert_eq!(
            parts,
            vec![
                ("[16:28:22 INFO]: ", PatternSegmentKind::Prefix, None),
                ("There are ", PatternSegmentKind::Match, None),
                ("3", PatternSegmentKind::Group, Some("n")),
                (" of", PatternSegmentKind::Match, None),
                (" a max of 20 players online: a, b, c", PatternSegmentKind::Text, None),
            ]
        );
        assert_eq!(first.variables, Some(vars(&[("n", "3")])));
        // 聊天里的同样文字：前缀之后是 <Steve>，以 ^ 开头的规则匹配不上
        assert_eq!(result.lines[1].variables, None);
        // 前缀对不上的行整行都是正文
        assert_eq!(result.lines[2].segments[0].kind, PatternSegmentKind::Text);

        let broken = test_pattern("(?<=x)y", &lines, Some(&paper));
        assert!(broken.error.is_some(), "Rust 正则不支持向后查找");
        assert!(broken.lines.iter().all(|line| line.variables.is_none()));
        assert_eq!(test_pattern("  ", &lines, None).error, None);
    }

    #[test]
    fn nested_groups_only_highlight_the_outer_one() {
        let result = test_pattern(
            r"(?<who>(?<first>\w)\w*) joined",
            &["Steve joined the game".to_owned()],
            None,
        );
        let line = &result.lines[0];
        let groups: Vec<&str> = line
            .segments
            .iter()
            .filter(|s| s.kind == PatternSegmentKind::Group)
            .map(|s| s.text.as_str())
            .collect();
        assert_eq!(groups, vec!["Steve"]);
        assert_eq!(line.variables, Some(vars(&[("first", "S"), ("who", "Steve")])));
    }
}
