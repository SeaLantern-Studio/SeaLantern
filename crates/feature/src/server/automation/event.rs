//! 从控制台日志和进程状态里认出自动任务的事件。
//!
//! 日志事件按原版（Java 版）服务端的输出格式识别：先去掉颜色码和行首的
//! `[时间 级别]: ` 之类的前缀，再匹配正文。自定义规则也匹配去掉前缀后的正文，
//! 和编辑器里的测试保持一致。

use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::Regex;
use sealantern_contract::automation::{AutomationEventKind, EventMatcher};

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
/// 与编辑器里的 `body()` 相同：去掉开头连续的 `[...]` 和随后的冒号。
static PREFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\[[^\]]*\]\s*(\[[^\]]*\]\s*)*:?\s*").expect("prefix pattern"));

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

/// 去掉颜色码和行首前缀后的日志正文。
pub fn log_body(line: &str) -> String {
    let plain = ANSI.replace_all(line, "");
    PREFIX.replace(plain.trim_end(), "").into_owned()
}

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

/// 服务器启动完成那一行。
pub fn is_ready_body(body: &str) -> bool {
    detect_log_event(body).is_some_and(|event| event.kind == AutomationEventKind::ServerReady)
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
    pub body: String,
    pub event: Option<DetectedEvent>,
}

impl ParsedLine {
    pub fn new(line: &str) -> Self {
        let body = log_body(line);
        let event = detect_log_event(&body);
        Self { body, event }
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

/// 把命令里的 `{名字}` 换成变量值；没有这个变量时原样保留。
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
                result.push_str(&variables[&after[..end]]);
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

    #[test]
    fn strips_colour_codes_and_prefixes() {
        assert_eq!(
            log_body("\x1b[m\x1b[0m[14:39:25 INFO]: Done (1.930s)! For help, type \"help\""),
            "Done (1.930s)! For help, type \"help\""
        );
        assert_eq!(
            log_body("[20:14:02] [Server thread/INFO]: Steve joined the game"),
            "Steve joined the game"
        );
        assert_eq!(
            log_body("[20:14:02] [Server thread/INFO] [minecraft/DedicatedServer]: Hi\r"),
            "Hi"
        );
    }

    #[test]
    fn detects_vanilla_events() {
        let detect = |line: &str| detect_log_event(&log_body(line)).map(|e| (e.kind, e.variables));
        assert_eq!(
            detect("[20:14:02] [Server thread/INFO]: Steve joined the game"),
            Some((AutomationEventKind::PlayerJoin, vars(&[("player", "Steve")])))
        );
        assert_eq!(
            detect("[20:14:02 INFO]: Steve left the game"),
            Some((AutomationEventKind::PlayerLeave, vars(&[("player", "Steve")])))
        );
        assert_eq!(
            detect(
                "[20:14:02 INFO]: Steve[/127.0.0.1:54321] logged in with entity id 12 at (1.0, 64.0, 2.0)"
            ),
            Some((
                AutomationEventKind::PlayerLogin,
                vars(&[("player", "Steve"), ("ip", "127.0.0.1")])
            ))
        );
        assert_eq!(
            detect("[20:14:30] [Async Chat Thread - #0/INFO]: [Not Secure] <Steve> !在线"),
            Some((
                AutomationEventKind::PlayerChat,
                vars(&[("player", "Steve"), ("message", "!在线")])
            ))
        );
        assert_eq!(
            detect("[20:15:11] [Server thread/INFO]: Alex has made the advancement [Stone Age]"),
            Some((
                AutomationEventKind::PlayerAdvancement,
                vars(&[("player", "Alex"), ("advancement", "Stone Age")])
            ))
        );
        assert_eq!(
            detect("[14:39:25 INFO]: Done (1.930s)! For help, type \"help\""),
            Some((AutomationEventKind::ServerReady, vars(&[("seconds", "1.930")])))
        );
        assert_eq!(
            detect(
                "[20:17:02] [Server thread/WARN]: Can't keep up! Is the server overloaded? Running 2034ms or 40 ticks behind"
            ),
            Some((AutomationEventKind::ServerLag, vars(&[("ms", "2034"), ("ticks", "40")])))
        );
        // 聊天里打出同样的文字不算
        assert_eq!(
            detect("[20:14:30 INFO]: <Steve> Alex joined the game").map(|(kind, _)| kind),
            Some(AutomationEventKind::PlayerChat)
        );
        assert!(!is_ready_body(&log_body("[1 INFO]: <Steve> Done (lol)!")));
        assert!(detect("[20:16:45 INFO]: Saved the game").is_none());
    }

    #[test]
    fn filters_by_player_and_keyword() {
        let mut chat = matcher(AutomationEventKind::PlayerChat);
        chat.players = vec![" steve ".into()];
        chat.keyword = "!在线".into();
        let chat = CompiledMatcher::new(&chat).unwrap();
        assert!(
            chat.match_line(&ParsedLine::new("[1 INFO]: <Steve> 查询 !在线"))
                .is_some()
        );
        assert!(
            chat.match_line(&ParsedLine::new("[1 INFO]: <Alex> !在线"))
                .is_none()
        );
        assert!(
            chat.match_line(&ParsedLine::new("[1 INFO]: <Steve> hello"))
                .is_none()
        );

        let join = CompiledMatcher::new(&matcher(AutomationEventKind::PlayerJoin)).unwrap();
        assert!(
            join.match_line(&ParsedLine::new("[1 INFO]: Alex joined the game"))
                .is_some()
        );
        assert!(
            join.match_line(&ParsedLine::new("[1 INFO]: Alex left the game"))
                .is_none()
        );
    }

    #[test]
    fn custom_patterns_expose_named_groups() {
        let mut custom = matcher(AutomationEventKind::Custom);
        custom.pattern = r"^(?<player>\w+) issued server command: /(?<cmd>\w+)".into();
        let custom = CompiledMatcher::new(&custom).unwrap();
        assert_eq!(
            custom.match_line(&ParsedLine::new(
                "\x1b[0m[1 INFO]: Steve issued server command: /home"
            )),
            Some(vars(&[("player", "Steve"), ("cmd", "home")]))
        );
        assert!(
            custom
                .match_line(&ParsedLine::new("[1 INFO]: nothing"))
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
                .match_line(&ParsedLine::new("[1 INFO]: Stopping server"))
                .is_none()
        );
    }

    #[test]
    fn substitutes_known_variables_only() {
        let variables = vars(&[("player", "Steve"), ("message", "{x}")]);
        assert_eq!(
            substitute("say 欢迎 {player}，你说 {message} {unknown} {", &variables),
            "say 欢迎 Steve，你说 {x} {unknown} {"
        );
        assert_eq!(substitute("say {player}{player}", &variables), "say SteveSteve");
    }
}
