//! 条件的表达式写法：和条件树互相翻译（条件编辑弹窗的“表达式”模式）。树是保存的格式，
//! 表达式只是另一种编辑方式。
//!
//! - 比较符 `== != > < >= <=`；`&&`（全部满足）比 `||`（任一满足）优先；括号是一个子组。
//! - 两边：变量、表达式、数字、没有空格的文字直接写（`{player}`、`{= {n} * 2}`、`Steve`）；
//!   带空格、特殊符号或空的文字加双引号（`"Steve Jobs"`、`""`），引号里用 `\"`、`\\` 转义。
//! - 格式化：每个条件一行，连接符放行首；括号后换行，里面缩进两格，右括号单独一行。

use sealantern_contract::automation::{
    CompareOp, Condition, ConditionGroup, ConditionItem, ConditionJoin, RunMessage,
};

/// 表达式写错的地方（行、列从 1 起，列按字符数），前端按 `automation.condition_text_<code>` 翻译。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextError {
    pub line: u32,
    pub column: u32,
    pub message: RunMessage,
}

const INDENT: &str = "  ";

/// 条件树写成表达式，并排好格式。
pub fn format(group: &ConditionGroup) -> String {
    let mut out = String::new();
    format_items(group, 0, &mut out);
    out
}

fn format_items(group: &ConditionGroup, depth: usize, out: &mut String) {
    let joiner = match group.join {
        ConditionJoin::All => "&&",
        ConditionJoin::Any => "||",
    };
    for (index, item) in group.items.iter().enumerate() {
        if index > 0 {
            out.push('\n');
            out.push_str(&INDENT.repeat(depth));
            out.push_str(joiner);
            out.push(' ');
        }
        match item {
            ConditionItem::Condition(condition) => {
                out.push_str(&format_operand(&condition.left));
                out.push(' ');
                out.push_str(op_text(condition.op));
                out.push(' ');
                out.push_str(&format_operand(&condition.right));
            }
            ConditionItem::Group(inner) if inner.items.is_empty() => out.push_str("()"),
            ConditionItem::Group(inner) => {
                out.push_str("(\n");
                out.push_str(&INDENT.repeat(depth + 1));
                format_items(inner, depth + 1, out);
                out.push('\n');
                out.push_str(&INDENT.repeat(depth));
                out.push(')');
            }
        }
    }
}

/// 条件树写成一行表达式（任务文件里用）：子组加括号，不换行。
pub fn format_inline(group: &ConditionGroup) -> String {
    let joiner = match group.join {
        ConditionJoin::All => " && ",
        ConditionJoin::Any => " || ",
    };
    group
        .items
        .iter()
        .map(|item| match item {
            ConditionItem::Condition(condition) => format!(
                "{} {} {}",
                format_operand(&condition.left),
                op_text(condition.op),
                format_operand(&condition.right)
            ),
            ConditionItem::Group(inner) => format!("({})", format_inline(inner)),
        })
        .collect::<Vec<_>>()
        .join(joiner)
}

fn op_text(op: CompareOp) -> &'static str {
    match op {
        CompareOp::Eq => "==",
        CompareOp::Ne => "!=",
        CompareOp::Gt => ">",
        CompareOp::Lt => "<",
        CompareOp::Ge => ">=",
        CompareOp::Le => "<=",
    }
}

/// 不用引号时一个值里不能出现的字符（`{…}` 里面除外）。
fn is_special(c: char) -> bool {
    c.is_whitespace() || matches!(c, '(' | ')' | '"' | '&' | '|' | '=' | '!' | '<' | '>')
}

/// 能不能不加引号直接写：不是空的，`{…}` 外面没有空格和特殊符号，大括号配对。
fn bare_ok(text: &str) -> bool {
    let mut depth = 0usize;
    for c in text.chars() {
        match c {
            '{' => depth += 1,
            '}' if depth == 0 => return false,
            '}' => depth -= 1,
            c if depth == 0 && is_special(c) => return false,
            _ => {}
        }
    }
    !text.is_empty() && depth == 0
}

fn format_operand(text: &str) -> String {
    if bare_ok(text) {
        return text.to_owned();
    }
    let escaped = text.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

// ---------------------------------------------------------------------------
// 解析
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Open,
    Close,
    And,
    Or,
    Op(CompareOp),
    Value(String),
    End,
}

/// 表达式解析成条件树。最外层不需要括号；空的表达式是一个空组（保存时会提示）。
pub fn parse(text: &str) -> Result<ConditionGroup, TextError> {
    let mut parser = Parser {
        chars: text.chars().collect(),
        position: 0,
        peeked: None,
        depth: 0,
    };
    if parser.peek()?.0 == Token::End {
        return Ok(ConditionGroup {
            join: ConditionJoin::All,
            items: Vec::new(),
        });
    }
    let item = parser.parse_or()?;
    let (token, at) = parser.peek()?;
    if token != Token::End {
        return Err(
            parser.error_at(at, RunMessage::new("unexpected").with("token", describe(&token)))
        );
    }
    Ok(match item {
        ConditionItem::Group(group) => group,
        condition => ConditionGroup {
            join: ConditionJoin::All,
            items: vec![condition],
        },
    })
}

struct Parser {
    chars: Vec<char>,
    position: usize,
    /// 看过还没用掉的那个记号和它开始的位置。
    peeked: Option<(Token, usize)>,
    /// 括号嵌套层数：限制住，超长的输入不会把栈用完。
    depth: usize,
}

/// 条件里括号最多嵌套几层。
pub const MAX_NESTING: usize = 64;

fn describe(token: &Token) -> String {
    match token {
        Token::Open => "(".into(),
        Token::Close => ")".into(),
        Token::And => "&&".into(),
        Token::Or => "||".into(),
        Token::Op(op) => op_text(*op).into(),
        Token::Value(value) => value.clone(),
        Token::End => String::new(),
    }
}

impl Parser {
    fn error_at(&self, at: usize, message: RunMessage) -> TextError {
        let before = &self.chars[..at.min(self.chars.len())];
        let line = before.iter().filter(|c| **c == '\n').count() + 1;
        let column = before.iter().rev().take_while(|c| **c != '\n').count() + 1;
        TextError {
            line: line as u32,
            column: column as u32,
            message,
        }
    }

    fn peek(&mut self) -> Result<(Token, usize), TextError> {
        if self.peeked.is_none() {
            let token = self.lex()?;
            self.peeked = Some(token);
        }
        Ok(self.peeked.clone().expect("peeked above"))
    }

    fn next(&mut self) -> Result<(Token, usize), TextError> {
        let token = self.peek()?;
        self.peeked = None;
        Ok(token)
    }

    fn char_at(&self, offset: usize) -> Option<char> {
        self.chars.get(self.position + offset).copied()
    }

    fn lex(&mut self) -> Result<(Token, usize), TextError> {
        while self.char_at(0).is_some_and(char::is_whitespace) {
            self.position += 1;
        }
        let start = self.position;
        let Some(c) = self.char_at(0) else {
            return Ok((Token::End, start));
        };
        let two = |a: char, b: char| c == a && self.char_at(1) == Some(b);
        let (token, length) = if c == '(' {
            (Token::Open, 1)
        } else if c == ')' {
            (Token::Close, 1)
        } else if two('&', '&') {
            (Token::And, 2)
        } else if two('|', '|') {
            (Token::Or, 2)
        } else if two('=', '=') {
            (Token::Op(CompareOp::Eq), 2)
        } else if two('!', '=') {
            (Token::Op(CompareOp::Ne), 2)
        } else if two('>', '=') {
            (Token::Op(CompareOp::Ge), 2)
        } else if two('<', '=') {
            (Token::Op(CompareOp::Le), 2)
        } else if c == '>' {
            (Token::Op(CompareOp::Gt), 1)
        } else if c == '<' {
            (Token::Op(CompareOp::Lt), 1)
        } else if c == '"' {
            return self.lex_quoted(start);
        } else if matches!(c, '&' | '|' | '=' | '!') {
            let code = match c {
                '&' => "single_and",
                '|' => "single_or",
                '=' => "single_equals",
                _ => "unexpected",
            };
            return Err(self.error_at(start, RunMessage::new(code).with("token", c)));
        } else {
            return self.lex_bare(start);
        };
        self.position += length;
        Ok((token, start))
    }

    fn lex_quoted(&mut self, start: usize) -> Result<(Token, usize), TextError> {
        self.position += 1;
        let mut value = String::new();
        loop {
            match self.char_at(0) {
                None => return Err(self.error_at(start, RunMessage::new("unclosed_quote"))),
                Some('"') => {
                    self.position += 1;
                    return Ok((Token::Value(value), start));
                }
                Some('\\') if matches!(self.char_at(1), Some('"' | '\\')) => {
                    value.push(self.char_at(1).expect("checked above"));
                    self.position += 2;
                }
                Some(c) => {
                    value.push(c);
                    self.position += 1;
                }
            }
        }
    }

    /// 没有引号的值：`{…}`（里面什么都可以有，大括号配对）和普通字符连在一起，到空格或特殊符号为止。
    fn lex_bare(&mut self, start: usize) -> Result<(Token, usize), TextError> {
        let mut value = String::new();
        while let Some(c) = self.char_at(0) {
            if c == '{' {
                let open = self.position;
                let mut depth = 0usize;
                loop {
                    let Some(inner) = self.char_at(0) else {
                        return Err(self.error_at(open, RunMessage::new("unclosed_brace")));
                    };
                    value.push(inner);
                    self.position += 1;
                    match inner {
                        '{' => depth += 1,
                        '}' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                }
            } else if c == '}' {
                return Err(
                    self.error_at(self.position, RunMessage::new("unexpected").with("token", c))
                );
            } else if is_special(c) {
                break;
            } else {
                value.push(c);
                self.position += 1;
            }
        }
        Ok((Token::Value(value), start))
    }

    fn parse_or(&mut self) -> Result<ConditionItem, TextError> {
        self.parse_chain(ConditionJoin::Any)
    }

    /// `a || b || …`（`Any`）或 `a && b && …`（`All`）；只有一项时就是那一项本身。
    fn parse_chain(&mut self, join: ConditionJoin) -> Result<ConditionItem, TextError> {
        let (separator, inner) = match join {
            ConditionJoin::Any => (Token::Or, ConditionJoin::All),
            ConditionJoin::All => (Token::And, ConditionJoin::All),
        };
        let mut items = vec![match join {
            ConditionJoin::Any => self.parse_chain(inner)?,
            ConditionJoin::All => self.parse_primary()?,
        }];
        while self.peek()?.0 == separator {
            self.next()?;
            items.push(match join {
                ConditionJoin::Any => self.parse_chain(inner)?,
                ConditionJoin::All => self.parse_primary()?,
            });
        }
        Ok(if items.len() == 1 {
            items.pop().expect("one item")
        } else {
            ConditionItem::Group(ConditionGroup { join, items })
        })
    }

    /// 括号里的一组，或者一个比较。括号总是一个子组（括号里只有一个比较也算一组）。
    fn parse_primary(&mut self) -> Result<ConditionItem, TextError> {
        let (token, at) = self.next()?;
        match token {
            Token::Open => {
                if self.depth >= MAX_NESTING {
                    return Err(
                        self.error_at(at, RunMessage::new("too_deep").with("max", MAX_NESTING))
                    );
                }
                if self.peek()?.0 == Token::Close {
                    self.next()?;
                    return Ok(ConditionItem::Group(ConditionGroup {
                        join: ConditionJoin::All,
                        items: Vec::new(),
                    }));
                }
                self.depth += 1;
                let inner = self.parse_or();
                self.depth -= 1;
                let inner = inner?;
                let (close, close_at) = self.next()?;
                if close != Token::Close {
                    let at = if close == Token::End { at } else { close_at };
                    return Err(self.error_at(at, RunMessage::new("missing_close")));
                }
                Ok(match inner {
                    ConditionItem::Group(group) => ConditionItem::Group(group),
                    condition => ConditionItem::Group(ConditionGroup {
                        join: ConditionJoin::All,
                        items: vec![condition],
                    }),
                })
            }
            Token::Value(left) => {
                let (token, op_at) = self.next()?;
                let Token::Op(op) = token else {
                    return Err(self.error_at(op_at, RunMessage::new("expected_operator")));
                };
                let (token, right_at) = self.next()?;
                let Token::Value(right) = token else {
                    return Err(self.error_at(right_at, RunMessage::new("expected_value")));
                };
                Ok(ConditionItem::Condition(Condition { left, op, right }))
            }
            Token::End => Err(self.error_at(at, RunMessage::new("expected_condition"))),
            other => {
                Err(self
                    .error_at(at, RunMessage::new("unexpected").with("token", describe(&other))))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cond(left: &str, op: CompareOp, right: &str) -> ConditionItem {
        ConditionItem::Condition(Condition {
            left: left.into(),
            op,
            right: right.into(),
        })
    }

    fn group(join: ConditionJoin, items: Vec<ConditionItem>) -> ConditionGroup {
        ConditionGroup { join, items }
    }

    fn sample() -> ConditionGroup {
        group(
            ConditionJoin::All,
            vec![
                cond("{n}", CompareOp::Gt, "3"),
                ConditionItem::Group(group(
                    ConditionJoin::Any,
                    vec![
                        cond("{player}", CompareOp::Eq, "Steve"),
                        cond("{player}", CompareOp::Eq, "Steve Jobs"),
                    ],
                )),
                cond("{= {n} % 2}", CompareOp::Eq, "0"),
            ],
        )
    }

    #[test]
    fn formats_with_leading_joiners_and_indented_groups() {
        assert_eq!(
            format(&sample()),
            "{n} > 3\n&& (\n  {player} == Steve\n  || {player} == \"Steve Jobs\"\n)\n&& {= {n} % 2} == 0"
        );
    }

    #[test]
    fn parse_and_format_round_trip() {
        assert_eq!(parse(&format(&sample())).unwrap(), sample());
        let tricky = group(
            ConditionJoin::Any,
            vec![
                cond("", CompareOp::Ne, "a \"b\" \\ c"),
                cond("{a}-{b}", CompareOp::Le, "x>y"),
                ConditionItem::Group(group(ConditionJoin::All, vec![])),
                ConditionItem::Group(group(
                    ConditionJoin::All,
                    vec![cond("1", CompareOp::Lt, "2")],
                )),
            ],
        );
        assert_eq!(parse(&format(&tricky)).unwrap(), tricky);
        assert_eq!(parse(&format_inline(&sample())).unwrap(), sample());
        assert_eq!(parse(&format_inline(&tricky)).unwrap(), tricky);
        assert!(!format_inline(&sample()).contains('\n'));
    }

    #[test]
    fn and_binds_tighter_than_or() {
        let parsed = parse("a == 1 || b == 2 && c == 3").unwrap();
        assert_eq!(
            parsed,
            group(
                ConditionJoin::Any,
                vec![
                    cond("a", CompareOp::Eq, "1"),
                    ConditionItem::Group(group(
                        ConditionJoin::All,
                        vec![cond("b", CompareOp::Eq, "2"), cond("c", CompareOp::Eq, "3")],
                    )),
                ],
            )
        );
        // 只有一个比较时是一个“全部满足”的组
        assert_eq!(
            parse("  {x} >= 2  ").unwrap(),
            group(ConditionJoin::All, vec![cond("{x}", CompareOp::Ge, "2")])
        );
        assert_eq!(parse("").unwrap(), group(ConditionJoin::All, vec![]));
    }

    #[test]
    fn errors_point_at_line_and_column() {
        let at = |text: &str| {
            let error = parse(text).unwrap_err();
            (error.line, error.column, error.message.code)
        };
        assert_eq!(at("a == 1\n&& (b == 2"), (2, 4, "missing_close".into()));
        assert_eq!(at("a = 1"), (1, 3, "single_equals".into()));
        assert_eq!(at("a == 1 & b == 2"), (1, 8, "single_and".into()));
        assert_eq!(at("a == \"x"), (1, 6, "unclosed_quote".into()));
        assert_eq!(at("{= 1 + 2 == 3"), (1, 1, "unclosed_brace".into()));
        assert_eq!(at("a 1"), (1, 3, "expected_operator".into()));
        assert_eq!(at("a == && b == 1"), (1, 6, "expected_value".into()));
        assert_eq!(at("a == 1 &&"), (1, 10, "expected_condition".into()));
        assert_eq!(at("a == 1 b == 2"), (1, 8, "unexpected".into()));
        // 太深的括号报错，不会把栈用完
        assert_eq!(at(&"(".repeat(100_000)).2, "too_deep");
    }
}
