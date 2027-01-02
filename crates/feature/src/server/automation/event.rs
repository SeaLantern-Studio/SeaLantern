//! 从控制台日志和进程状态里认出自动任务的事件。
//!
//! 日志的前缀（时间、线程、级别等）各个核心都不一样，管理员也能改日志配置，
//! 所以要先认出这台服务器的日志格式（[`LogFormat`]），再把前缀和正文分开：
//!
//! 1. 按服务端的体系（Bukkit、Forge、Fabric 等，来自服务端识别的结果）或核心名选内置格式；
//! 2. 服务器启动完成后发一条 `list`，用它的回应校准这次运行实际的格式；
//! 3. 都认不出时宁可不触发：前缀对不上的行，内置事件一律不匹配。
//!
//! 内置事件从正文开头匹配。自定义规则匹配去掉前缀后的正文；认不出格式、或者这一行的前缀
//! 对不上（比如多行输出的后续行）时匹配整行，不依赖格式识别。自定义规则还可以加一个前缀
//! 条件，只在前缀里匹配（没有前缀的行不满足）。
//!
//! 为什么要分开前缀和正文：正文里可能是玩家打的字，整行匹配的话，玩家在聊天里打
//! `Steve joined the game` 就能冒充 Steve 加入。从正文开头匹配，聊天行的正文以 `<玩家>`
//! 开头，冒充不了；前缀是服务器写的，玩家改不了，在前缀里匹配也安全。

use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::Regex;
use sealantern_contract::automation::{
    AutomationEventKind, EventMatcher, LogFormatStatus, LogPart, PatternSegment,
    PatternSegmentKind, PatternTest, PatternTestLine,
};

use super::regex_error::regex_problem;
use crate::server::log::strip_ansi;

/// 事件带出的变量，在命令里用 `{名字}` 引用（替换见 [`super::expr`]）。
pub type EventVariables = BTreeMap<String, String>;

/// 认出的一个事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedEvent {
    pub kind: AutomationEventKind,
    pub variables: EventVariables,
}

/// `list` 的回应：新版 `There are 0 of a max of 20 players online`，旧版 `There are 0/20 players online`。
static LIST_RESPONSE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"There are \d+(?: of a max(?: of)? \d+| ?/ ?\d+) players online")
        .expect("list response pattern")
});

/// Bukkit 系（Paper、Spigot 及混合核心）控制台：`[12:00:00 INFO]: `；插件（或具名的
/// 日志源）输出的行多一段来源 `[12:00:00 INFO] [Essentials]: `，来源也算前缀。
const BUKKIT_PREFIX: &str = r"^\[[^\]]*\](?: \[[^\]]*\])?: ";
/// Bukkit 系服务器自己（不是插件）输出的行：没有来源那一段。内置事件只认这种行，
/// 插件把加入消息之类转发出来再打印一遍时不会重复触发。
const BUKKIT_OWN_PREFIX: &str = r"^\[[^\]]*\]: ";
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
    "pufferfish_purpur",
    "divinemc",
    "aspaper",
    "canvas",
    "pluto",
    "craftbukkit",
    "bukkit",
];
const VANILLA_CORES: &[&str] = &["vanilla", "spongevanilla"];
const FORGE_CORES: &[&str] = &["forge", "neoforge", "spongeforge"];
const FABRIC_CORES: &[&str] = &["fabric", "quilt", "legacy-fabric"];

/// 一台服务器的日志格式：用来把前缀和正文分开。
#[derive(Debug, Clone)]
pub struct LogFormat {
    prefix: Regex,
    /// 服务器自己输出的行的前缀（不带插件来源），内置事件只认这种行；为空时所有对得上
    /// 前缀的行都算。
    own: Option<Regex>,
    status: LogFormatStatus,
}

/// 内置的几种控制台格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogFamily {
    Bukkit,
    Vanilla,
    Forge,
    Fabric,
}

/// 按服务端识别的结果选格式：`category` 是类别（`java_game_server`、`proxy`……），
/// `ecosystems` 是体系（`bukkit`、`paper`、`forge`……，混合核心同时有 Bukkit 和 Forge）。
/// 识别结果能确定时返回 `Some`：代理端、基岩版是 `Some(None)`（没有内置格式）；
/// 看不出来时返回 `None`，由调用方退回按核心名判断。
pub fn family_for_ecosystems(category: &str, ecosystems: &[String]) -> Option<Option<LogFamily>> {
    if matches!(category, "proxy" | "bedrock_game_server" | "limbo") {
        return Some(None);
    }
    let has = |names: &[&str]| ecosystems.iter().any(|item| names.contains(&item.as_str()));
    // 有 Bukkit 的都用 Bukkit 的格式（混合核心也是）
    if has(&["bukkit", "paper"]) {
        Some(Some(LogFamily::Bukkit))
    } else if has(&["forge", "neoforge"]) {
        Some(Some(LogFamily::Forge))
    } else if has(&["fabric", "quilt", "legacy_fabric"]) {
        Some(Some(LogFamily::Fabric))
    } else if has(&["vanilla", "sponge"]) {
        // 新版 SpongeVanilla 和原版格式一样
        Some(Some(LogFamily::Vanilla))
    } else if has(&["bungee", "velocity"]) {
        Some(None)
    } else {
        None
    }
}

/// 按核心名判断体系（没有识别结果、现场也识别不出来时用）：混合核心按名字里「包含」，
/// 其他按「相等或以 名字- 开头」。代理端和不认识的核心没有。
pub fn family_for_core(core_type: &str) -> Option<LogFamily> {
    let key = core_type.trim().to_ascii_lowercase();
    let is = |names: &[&str]| {
        names
            .iter()
            .any(|name| key == *name || key.starts_with(&format!("{name}-")))
    };
    if HYBRID_CORES.iter().any(|name| key.contains(name)) || is(BUKKIT_CORES) {
        Some(LogFamily::Bukkit)
    } else if is(VANILLA_CORES) {
        Some(LogFamily::Vanilla)
    } else if is(FORGE_CORES) {
        Some(LogFamily::Forge)
    } else if is(FABRIC_CORES) {
        Some(LogFamily::Fabric)
    } else {
        None
    }
}

impl LogFormat {
    /// 按核心名取内置格式；代理端和不认识的核心没有。
    pub fn for_core(core_type: &str) -> Option<Self> {
        family_for_core(core_type).map(Self::for_family)
    }

    /// 某种内置格式。
    pub fn for_family(family: LogFamily) -> Self {
        let (prefix, own) = match family {
            LogFamily::Bukkit => (BUKKIT_PREFIX, Some(BUKKIT_OWN_PREFIX)),
            LogFamily::Vanilla => (VANILLA_PREFIX, None),
            LogFamily::Forge => (FORGE_PREFIX, None),
            LogFamily::Fabric => (FABRIC_PREFIX, None),
        };
        Self {
            prefix: Regex::new(prefix).expect("built-in log prefix"),
            own: own.map(|own| Regex::new(own).expect("built-in log prefix")),
            status: LogFormatStatus::Core,
        }
    }

    /// 用 `list` 的回应校准：回应前面的部分就是前缀，方括号、圆括号里的内容和数字
    /// 当作可变部分。不是 `list` 回应，或者前缀里有 `<`（聊天里伪造的）时返回 `None`。
    ///
    /// `list` 的回应是服务器自己输出的，不带插件来源。前缀以“方括号 + 冒号”结尾时
    /// （Bukkit 系、原版都是），冒号前允许多一段可有可无的 `[来源]`，插件输出的行也能分开。
    pub fn calibrate(line: &str) -> Option<Self> {
        let plain = strip_ansi(line);
        let found = LIST_RESPONSE.find(&plain)?;
        let prefix = &plain[..found.start()];
        if prefix.contains('<') {
            return None;
        }
        let own = generalize(prefix);
        let (prefix, own) = match own.strip_suffix(r":\s+") {
            Some(head) if head.ends_with(r"\]") => (
                Regex::new(&format!(r"{head}(?: \[[^\]]*\])?:\s+")).ok()?,
                Some(Regex::new(&own).ok()?),
            ),
            _ => (Regex::new(&own).ok()?, None),
        };
        Some(Self {
            prefix,
            own,
            status: LogFormatStatus::Calibrated,
        })
    }

    /// 用户手动填写的前缀正则。和自动识别的一样，只认从行首开始的匹配。
    /// 分不出哪些行是插件输出的，所有对得上的行都给内置事件认。
    pub fn manual(pattern: &str) -> Result<Self, regex::Error> {
        Ok(Self {
            prefix: Regex::new(pattern)?,
            own: None,
            status: LogFormatStatus::Manual,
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
        prefix_end(&self.prefix, plain).map(|end| &plain[end..])
    }

    /// 这一行是不是服务器自己输出的（不是插件），内置事件只认这种行。
    fn is_own_line(&self, plain: &str) -> bool {
        match &self.own {
            Some(own) => prefix_end(own, plain) == prefix_end(&self.prefix, plain),
            None => true,
        }
    }
}

/// 前缀从行首开始匹配到哪里；不是从行首开始的匹配不算。
fn prefix_end(prefix: &Regex, plain: &str) -> Option<usize> {
    prefix
        .find(plain)
        .filter(|found| found.start() == 0)
        .map(|found| found.end())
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

/// 启动完成那一行（各服务端实测）：
/// - 绝大多数核心是 `Done (6.793s)! For help, type "help"`，Velocity 是 `Done (0.48s)! `（没有后半句），
///   所以只认到 `)!`，括号里必须是「数字 + s」；
/// - Banner 是中文的 `加载完成 (10.574s)！如需帮助…`（全角感叹号）；
/// - BungeeCord 一类代理端（BungeeCord、Lightfall、Travertine）没有这一行，
///   开始监听端口（`Listening on /0.0.0.0:25577`）就是启动完成。只对这类核心认，
///   普通服务器上插件开端口打出的类似一行不算。
static READY_ANYWHERE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"Done \(([\d.,]+)s\)!|加载完成 \(([\d.,]+)s\)！").expect("ready pattern")
});
static BUNGEE_READY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"Listening on /\S+:\d+").expect("bungee ready pattern"));

/// 服务端识别结果是不是 BungeeCord 一类代理端。
pub fn is_bungee(ecosystems: &[String]) -> bool {
    ecosystems.iter().any(|item| item == "bungee")
}

/// 按核心名判断是不是 BungeeCord 一类代理端（没有识别结果时用）。
pub fn is_bungee_core(core_type: &str) -> bool {
    sealantern_core::provisioning::CoreKind::from_filename(core_type).is_bungee_proxy()
}

/// 启动完成那一行（见 [`READY_ANYWHERE`]），认出时给出变量（`seconds`：启动用了几秒，
/// 代理端那一行没有用时，为空）。「等待启动完成」和「启动完成」事件共用这一个判断。
///
/// 这一行套得上日志格式的前缀时按正文开头判断（Bukkit 系只认服务器自己的行，插件转打的不算；
/// BungeeCord 一类填了手动前缀时，正文以开始监听端口开头就算）；
/// 套不上（核心认错、改过 log4j 前缀）或者没有日志格式时在整行里找：启动完成之前玩家进不来，
/// 聊天伪造不了，事件那边每次启动也只认第一次。
pub fn ready_line(line: &str, format: Option<&LogFormat>, bungee: bool) -> Option<EventVariables> {
    let parsed = ParsedLine::new(line, format);
    let seconds = |value: &str| EventVariables::from([("seconds".to_owned(), value.to_owned())]);
    if parsed.prefix.is_some() {
        let listening = bungee
            && BUNGEE_READY
                .find(&parsed.body)
                .is_some_and(|found| found.start() == 0);
        return parsed
            .event
            .filter(|event| event.kind == AutomationEventKind::ServerReady)
            .map(|event| event.variables)
            .or_else(|| listening.then(|| seconds("")));
    }
    if let Some(captures) = READY_ANYWHERE.captures(&parsed.body) {
        let value = captures
            .get(1)
            .or_else(|| captures.get(2))
            .map_or("", |m| m.as_str());
        return Some(seconds(value));
    }
    (bungee && BUNGEE_READY.is_match(&parsed.body)).then(|| seconds(""))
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
        // Banner 的中文版（见 [`READY_ANYWHERE`]）
        rule(AutomationEventKind::ServerReady, r"^加载完成 \(([\d.,]+)s\)！", &["seconds"]),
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

/// 玩家类事件：可以按玩家筛选，带 `player` 变量。
pub fn is_player_event(kind: AutomationEventKind) -> bool {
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
    /// 自定义规则（仅 `custom`）。
    custom: Option<CustomRule>,
}

/// 自定义规则里的一个正则（前缀、正文各一个，写法和处理完全一样）。空的表示不限，不编译。
pub fn compile_pattern(pattern: &str) -> Result<Option<Regex>, regex::Error> {
    if pattern.trim().is_empty() {
        Ok(None)
    } else {
        Regex::new(pattern).map(Some)
    }
}

/// 服务器崩溃事件带出的退出码变量名。
pub const CRASH_EXIT_CODE: &str = "exit_code";

/// 事件带出的变量名（编辑页列出可用变量）：内置事件是固定的几个，自定义规则是两个正则里的
/// 命名分组（编译不了的正则不算），顺序和执行时填变量的一致。
pub fn matcher_variable_names(matcher: &EventMatcher) -> Vec<String> {
    match matcher.event {
        AutomationEventKind::Custom => {
            let mut names: Vec<String> = Vec::new();
            for (_, pattern) in matcher_patterns(matcher) {
                if let Ok(Some(regex)) = compile_pattern(pattern) {
                    for name in regex.capture_names().flatten() {
                        if !names.iter().any(|known| known == name) {
                            names.push(name.to_owned());
                        }
                    }
                }
            }
            names
        }
        AutomationEventKind::ServerCrashed => vec![CRASH_EXIT_CODE.to_owned()],
        kind => BUILT_INS
            .iter()
            .find(|rule| rule.kind == kind)
            .map(|rule| rule.names.iter().map(|name| (*name).to_owned()).collect())
            .unwrap_or_default(),
    }
}

/// 正则里的命名分组，按出现的顺序；编译不了时为空。
fn group_names(regex: Option<&Regex>) -> Vec<String> {
    regex
        .map_or_else(Vec::new, |regex| regex.capture_names().flatten().map(str::to_owned).collect())
}

/// 自定义规则的两个正则，按 [`LogPart`] 对应。
pub fn matcher_patterns(matcher: &EventMatcher) -> [(LogPart, &str); 2] {
    [
        (LogPart::Prefix, matcher.prefix_pattern.as_str()),
        (LogPart::Body, matcher.body_pattern.as_str()),
    ]
}

/// 自定义规则：前缀、正文各一个正则，填了的都要满足。
#[derive(Debug, Clone)]
struct CustomRule {
    parts: Vec<(LogPart, Regex)>,
}

impl CustomRule {
    /// 有一个编译不了时为 `None`。
    fn compile(matcher: &EventMatcher) -> Option<Self> {
        let mut parts = Vec::new();
        for (part, pattern) in matcher_patterns(matcher) {
            if let Some(regex) = compile_pattern(pattern).ok()? {
                parts.push((part, regex));
            }
        }
        Some(Self { parts })
    }

    /// 填了的都匹配上时返回所有命名分组（同名时正文的为准）。这一行没有要匹配的那一段
    /// （认不出前缀）时不算匹配。
    fn variables(&self, line: &ParsedLine) -> Option<EventVariables> {
        let mut variables = EventVariables::new();
        for (part, regex) in &self.parts {
            let captures = regex.captures(line.part(*part)?)?;
            variables.extend(named_groups(regex, &captures));
        }
        Some(variables)
    }
}

/// 一次匹配里命名分组的值。
fn named_groups(regex: &Regex, captures: &regex::Captures<'_>) -> EventVariables {
    regex
        .capture_names()
        .flatten()
        .filter_map(|name| Some((name.to_owned(), captures.name(name)?.as_str().to_owned())))
        .collect()
}

/// 一行日志：前缀、正文和认出的内置事件，同一行给多个条件匹配时只算一次。
#[derive(Debug, Clone)]
pub struct ParsedLine {
    /// 认出的前缀；前缀对不上（或认不出格式）时为空。
    pub prefix: Option<String>,
    /// 自定义规则匹配的文字：认得出前缀时是正文，否则是整行（去掉颜色码）。
    pub body: String,
    /// 内置事件；前缀对不上、认不出格式，或者是插件输出的行时为空。
    pub event: Option<DetectedEvent>,
}

impl ParsedLine {
    /// 一行里的某一段；认不出前缀的行没有前缀。
    pub fn part(&self, part: LogPart) -> Option<&str> {
        match part {
            LogPart::Prefix => self.prefix.as_deref(),
            LogPart::Body => Some(&self.body),
        }
    }

    pub fn new(line: &str, format: Option<&LogFormat>) -> Self {
        let plain = strip_ansi(line);
        let Some((format, end)) =
            format.and_then(|format| prefix_end(&format.prefix, &plain).map(|end| (format, end)))
        else {
            return Self { prefix: None, body: plain, event: None };
        };
        let body = plain[end..].to_owned();
        let event = if format.is_own_line(&plain) {
            detect_log_event(&body)
        } else {
            None
        };
        Self {
            prefix: Some(plain[..end].to_owned()),
            body,
            event,
        }
    }
}

impl CompiledMatcher {
    /// 自定义规则编译不了时返回 `None`（保存和读文件时都校验过，这里只是兜底）。
    pub fn new(matcher: &EventMatcher) -> Option<Self> {
        let custom = if matcher.event == AutomationEventKind::Custom {
            Some(CustomRule::compile(matcher)?)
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
            custom,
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
        if let Some(custom) = &self.custom {
            return custom.variables(line);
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

/// 用执行时相同的引擎和前缀处理，测试自定义规则里的一个正则：`part` 是它匹配哪一段。
/// 每行拆成前缀、正文，测的那一段里再拆出匹配和命名分组。正则为空时只拆前缀和正文
/// （日志格式弹窗试前缀用）。
pub fn test_pattern(
    part: LogPart,
    pattern: &str,
    lines: &[String],
    format: Option<&LogFormat>,
) -> PatternTest {
    let (regex, error) = match compile_pattern(pattern) {
        Ok(regex) => (regex, None),
        Err(error) => (None, Some(regex_problem(pattern, &error))),
    };
    let lines = lines
        .iter()
        .map(|line| test_line(&ParsedLine::new(line, format), part, regex.as_ref()))
        .collect();
    PatternTest {
        error,
        lines,
        groups: group_names(regex.as_ref()),
    }
}

/// 试一个手动填写的前缀：每行拆成前缀和正文两段，前缀对不上的行只有正文一段。
/// 正则写错时 `error` 里是原因，`lines` 为空。
pub fn test_prefix(prefix: &str, lines: &[String]) -> PatternTest {
    match LogFormat::manual(prefix) {
        Ok(format) => test_pattern(LogPart::Body, "", lines, Some(&format)),
        Err(error) => PatternTest {
            error: Some(regex_problem(prefix, &error)),
            lines: Vec::new(),
            groups: Vec::new(),
        },
    }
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
    text: &str,
    cursor: &mut usize,
    end: usize,
    kind: PatternSegmentKind,
    group: Option<&str>,
) {
    if end > *cursor {
        segments.push(segment(&text[*cursor..end], kind, group));
        *cursor = end;
    }
}

fn test_line(line: &ParsedLine, part: LogPart, regex: Option<&Regex>) -> PatternTestLine {
    let mut segments = Vec::new();
    let mut variables = None;
    for (current, plain) in [
        (LogPart::Prefix, PatternSegmentKind::Prefix),
        (LogPart::Body, PatternSegmentKind::Text),
    ] {
        let Some(text) = line.part(current) else {
            continue;
        };
        let matched = regex
            .filter(|_| current == part)
            .and_then(|regex| regex.captures(text).map(|captures| (regex, captures)));
        if let Some((regex, captures)) = &matched {
            variables = Some(named_groups(regex, captures));
        }
        mark(
            &mut segments,
            text,
            matched.as_ref().map(|(regex, captures)| (*regex, captures)),
            plain,
        );
    }
    PatternTestLine { segments, variables }
}

/// 把一段文字按匹配拆开放进去：没匹配的部分是 `plain`（前缀或正文），匹配的是 `Match`，
/// 命名分组是 `Group`。
fn mark(
    segments: &mut Vec<PatternSegment>,
    text: &str,
    matched: Option<(&Regex, &regex::Captures<'_>)>,
    plain: PatternSegmentKind,
) {
    let Some((regex, captures)) = matched else {
        if !text.is_empty() {
            segments.push(segment(text, plain, None));
        }
        return;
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
    push_until(segments, text, &mut cursor, whole.start(), plain, None);
    for (start, end, name) in groups {
        if start < cursor {
            continue;
        }
        push_until(segments, text, &mut cursor, start, PatternSegmentKind::Match, None);
        push_until(segments, text, &mut cursor, end, PatternSegmentKind::Group, Some(name));
    }
    push_until(segments, text, &mut cursor, whole.end(), PatternSegmentKind::Match, None);
    push_until(segments, text, &mut cursor, text.len(), plain, None);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_follow_the_detected_ecosystems() {
        let of = |category: &str, ecosystems: &[&str]| {
            let ecosystems: Vec<String> =
                ecosystems.iter().map(|item| (*item).to_owned()).collect();
            family_for_ecosystems(category, &ecosystems)
        };
        // 混合核心（Bukkit + Forge）用 Bukkit 的格式
        assert_eq!(of("java_game_server", &["bukkit", "forge"]), Some(Some(LogFamily::Bukkit)));
        assert_eq!(of("java_game_server", &["neoforge"]), Some(Some(LogFamily::Forge)));
        assert_eq!(of("java_game_server", &["quilt"]), Some(Some(LogFamily::Fabric)));
        assert_eq!(of("java_game_server", &["sponge", "vanilla"]), Some(Some(LogFamily::Vanilla)));
        assert_eq!(of("proxy", &["velocity"]), Some(None));
        assert_eq!(of("unknown", &[]), None);
        // 按核心名：原来的规则，补上两个漏掉的
        assert_eq!(family_for_core("pufferfish_purpur"), Some(LogFamily::Bukkit));
        assert_eq!(family_for_core("spongeforge"), Some(LogFamily::Forge));
        assert_eq!(family_for_core("arclight-neoforge"), Some(LogFamily::Bukkit));
        assert_eq!(family_for_core("velocity"), None);
    }

    fn matcher(event: AutomationEventKind) -> EventMatcher {
        EventMatcher {
            event,
            players: Vec::new(),
            keyword: String::new(),
            prefix_pattern: String::new(),
            body_pattern: String::new(),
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
    fn ready_lines_from_every_tested_core() {
        let paper = core("paper");
        let vanilla = LogFormat::for_family(LogFamily::Vanilla);
        let seconds = |line: &str, format: Option<&LogFormat>, bungee: bool| {
            ready_line(line, format, bungee).map(|variables| variables["seconds"].clone())
        };
        // 按格式拆得开：按正文开头判断
        assert_eq!(
            seconds("[1 INFO]: Done (6.793s)! For help, type \"help\"", Some(&paper), false),
            Some("6.793".into())
        );
        assert_eq!(
            seconds(
                "[12:00:00] [Server thread/INFO]: Done (1.464s)! For help",
                Some(&vanilla),
                false
            ),
            Some("1.464".into())
        );
        // Banner 的中文版、Velocity 没有后半句
        assert_eq!(
            seconds(
                "[1 INFO]: 加载完成 (10.574s)！如需帮助，请键入 \"help\" 或 \"?\"",
                Some(&paper),
                false
            ),
            Some("10.574".into())
        );
        assert_eq!(seconds("[1 INFO]: Done (0.48s)! ", None, false), Some("0.48".into()));
        // 聊天、插件转打的行、括号里不是「数字 + s」的都不算
        assert_eq!(seconds("[1 INFO]: <Steve> Done (1.0s)!", Some(&paper), false), None);
        assert_eq!(seconds("[1 INFO] [SomePlugin]: Done (0.3s)!", Some(&paper), false), None);
        assert_eq!(seconds("12:00 | Done (lol)!", None, false), None);
        // 前缀套不上（改过 log4j 前缀）、没有格式：整行里找
        assert_eq!(
            seconds("12:00 | Done (3.4s)! For help", Some(&paper), false),
            Some("3.4".into())
        );
        assert_eq!(seconds("12:00 | Done (3.4s)! For help", None, false), Some("3.4".into()));
        assert_eq!(seconds("12:00 | Preparing spawn area: 85%", None, false), None);
        // BungeeCord 一类只认开始监听端口；别的服务器上同样的行不算
        assert_eq!(
            seconds("12:00:00 [INFO] Listening on /0.0.0.0:25577", None, true),
            Some(String::new())
        );
        assert_eq!(seconds("12:00:00 [INFO] Listening on /0.0.0.0:25577", None, false), None);
        // 填了手动前缀的 BungeeCord：按正文开头认，插件打出来的同样一句不算
        let manual = LogFormat::manual(r"^\d{2}:\d{2}:\d{2} \[\w+\] ").unwrap();
        assert_eq!(
            seconds("12:00:00 [INFO] Listening on /0.0.0.0:25577", Some(&manual), true),
            Some(String::new())
        );
        assert_eq!(
            seconds("12:00:00 [INFO] Listening on /0.0.0.0:25577", Some(&manual), false),
            None
        );
        assert_eq!(
            seconds("12:00:00 [INFO] [Plugin] Listening on /0.0.0.0:8100", Some(&manual), true),
            None
        );
        assert!(is_bungee_core("BungeeCord") && is_bungee_core("travertine"));
        assert!(is_bungee_core("Lightfall") && !is_bungee_core("velocity"));
        assert!(is_bungee(&["bungee".into()]) && !is_bungee(&["velocity".into()]));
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
        custom.body_pattern = r"^(?<player>\w+) issued server command: /(?<cmd>\w+)".into();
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
        broken.body_pattern = "(".into();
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
    fn pattern_test_splits_lines_like_the_runtime() {
        let paper = core("paper");
        let lines = vec![
            "\x1b[0m[16:28:22 INFO]: There are 3 of a max of 20 players online: a, b, c".to_owned(),
            "[16:28:23 INFO]: <Steve> There are 9 of".to_owned(),
            "no prefix here".to_owned(),
        ];
        let result = test_pattern(LogPart::Body, r"^There are (?<n>\d+) of", &lines, Some(&paper));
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

        let broken = test_pattern(LogPart::Body, "(?<=x)y", &lines, Some(&paper));
        assert!(broken.error.is_some(), "Rust 正则不支持向后查找");
        assert!(broken.lines.iter().all(|line| line.variables.is_none()));
        assert_eq!(test_pattern(LogPart::Body, "  ", &lines, None).error, None);
    }

    #[test]
    fn plugin_lines_split_their_source_into_the_prefix() {
        let calibrated =
            LogFormat::calibrate("[12:00:00 INFO]: There are 0 of a max of 20 players online")
                .unwrap();
        for format in [core("paper"), calibrated] {
            let plugin = ParsedLine::new(
                "[12:00:01 INFO] [Essentials]: Steve joined the game",
                Some(&format),
            );
            assert_eq!(plugin.prefix.as_deref(), Some("[12:00:01 INFO] [Essentials]: "));
            assert_eq!(plugin.body, "Steve joined the game");
            // 插件输出的行不认内置事件
            assert_eq!(plugin.event, None);

            let own = ParsedLine::new("[12:00:02 INFO]: Steve joined the game", Some(&format));
            assert_eq!(own.event.unwrap().kind, AutomationEventKind::PlayerJoin);

            // 聊天里打的方括号不会被当成来源
            let chat = ParsedLine::new(
                "[12:00:03 INFO]: <Alex> [x]: Steve joined the game",
                Some(&format),
            );
            assert_eq!(chat.prefix.as_deref(), Some("[12:00:03 INFO]: "));
            assert_eq!(chat.event.unwrap().kind, AutomationEventKind::PlayerChat);
        }
    }

    #[test]
    fn nested_groups_only_highlight_the_outer_one() {
        let result = test_pattern(
            LogPart::Body,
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
