//! 自动任务里的变量、表达式和条件。
//!
//! - 文字里的 `{名字}` 换成变量值，`{= 表达式}` 换成算出来的结果。合法的 JSON、NBT、
//!   目标选择器里 `{` 后面都不会紧跟 `=`，所以不会和命令本身的内容撞。
//! - 变量值只替换一次，替换进来的内容不会再当表达式算（玩家聊天里打 `{= …}` 也只是文字）。
//! - 表达式用十进制定点数计算（0.1 + 0.2 = 0.3），支持加减乘除、取余、括号、取负号和
//!   `floor()`、`round()`、`ceil()`；结果保留 6 位小数并去掉末尾的 0。
//! - 写法错误保存时检查（[`Template::parse`]）；变量不存在、值不是数字等只能执行时发现
//!   （[`EvalError`]），这一步按失败处理。

use std::cmp::Ordering;

use rust_decimal::prelude::ToPrimitive;
use rust_decimal::{Decimal, RoundingStrategy};
use sealantern_contract::automation::{
    CompareOp, ConditionCheck, ConditionGroup, ConditionItem, ConditionJoin, RunMessage,
};

use super::event::{EventVariables, sanitize};

/// 循环最多几轮。次数保护只管任务多久触发一次，管不到一次执行里发多少命令，所以循环自己限；
/// 每个循环各自算，嵌套时相乘。算出来超过时这一步失败，不悄悄截断。
pub const LOOP_MAX_ROUNDS: u32 = 200;

/// 结果保留几位小数。
const DECIMAL_PLACES: u32 = 6;

/// 变量名：字母、数字、下划线，不能以数字开头。
pub fn is_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// 执行时能用的变量，一层一层叠起来：事件变量在最外层，监听匹配到的、循环的轮次、
/// 分支里新建的各占一层，离开分支时去掉。
#[derive(Debug, Clone, Default)]
pub struct Scopes {
    layers: Vec<EventVariables>,
}

impl Scopes {
    pub fn new(base: EventVariables) -> Self {
        Self { layers: vec![base] }
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.layers
            .iter()
            .rev()
            .find_map(|layer| layer.get(name).map(String::as_str))
    }

    /// 外层已经有这个变量就改它的值，没有就在最内层新建。
    pub fn set(&mut self, name: &str, value: String) {
        if let Some(layer) = self
            .layers
            .iter_mut()
            .rev()
            .find(|layer| layer.contains_key(name))
        {
            layer.insert(name.to_owned(), value);
        } else if let Some(layer) = self.layers.last_mut() {
            layer.insert(name.to_owned(), value);
        }
    }

    pub fn push(&mut self, layer: EventVariables) {
        self.layers.push(layer);
    }

    pub fn pop(&mut self) {
        if self.layers.len() > 1 {
            self.layers.pop();
        }
    }
}

/// 写法错误（保存时检查）：哪个表达式（原文，如 `{= 2 *}`）、哪里不对。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxError {
    pub expression: String,
    pub detail: String,
}

impl std::fmt::Display for SyntaxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.expression, self.detail)
    }
}

/// 执行时算不出来的原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EvalError {
    /// 用到的变量不存在。
    MissingVariable { name: String },
    /// 表达式里的变量值不是数字。
    NotANumber { name: String, value: String },
    /// 除以 0（含取余）。
    DivideByZero { expression: String },
    /// 超出能表示的范围。
    Overflow { expression: String },
    /// 文字只能比等于、不等于。
    TextOrder { left: String, right: String },
    /// 循环次数不是 1 到 200 的整数。
    LoopTimes { value: String },
    /// 写法错误（保存时就会被挡下，正常执行不会遇到）。
    Invalid { detail: String },
}

impl EvalError {
    /// 写进执行记录的说明，前端按 `automation.msg_<code>` 翻译。
    pub fn message(&self) -> RunMessage {
        match self {
            Self::MissingVariable { name } => {
                RunMessage::new("variable_missing").with("name", name)
            }
            Self::NotANumber { name, value } => RunMessage::new("variable_not_number")
                .with("name", name)
                .with("value", value),
            Self::DivideByZero { expression } => {
                RunMessage::new("divide_by_zero").with("expression", expression)
            }
            Self::Overflow { expression } => {
                RunMessage::new("number_overflow").with("expression", expression)
            }
            Self::TextOrder { left, right } => RunMessage::new("text_order_compare")
                .with("left", left)
                .with("right", right),
            Self::LoopTimes { value } => RunMessage::new("loop_times_invalid")
                .with("value", value)
                .with("max", LOOP_MAX_ROUNDS),
            Self::Invalid { detail } => {
                RunMessage::new("expression_invalid").with("detail", detail)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 文字模板
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Segment {
    Text(String),
    Var(String),
    Expr { source: String, expr: Expr },
}

/// 解析好的一段文字：普通文字、`{变量}`、`{= 表达式}`。
#[derive(Debug, Clone, PartialEq)]
pub struct Template(Vec<Segment>);

impl Template {
    pub fn parse(text: &str) -> Result<Self, SyntaxError> {
        let mut segments = Vec::new();
        let mut plain = String::new();
        let mut rest = text;
        while let Some(start) = rest.find('{') {
            plain.push_str(&rest[..start]);
            let after = &rest[start + 1..];
            if let Some(body) = after.strip_prefix('=') {
                let end = closing_brace(body).ok_or_else(|| SyntaxError {
                    expression: format!("{{={body}"),
                    detail: "missing `}`".into(),
                })?;
                let source = body[..end].trim().to_owned();
                let expr = Parser::parse(&source).map_err(|detail| SyntaxError {
                    expression: format!("{{={}}}", &body[..end]),
                    detail,
                })?;
                if !plain.is_empty() {
                    segments.push(Segment::Text(std::mem::take(&mut plain)));
                }
                segments.push(Segment::Expr { source, expr });
                rest = &body[end + 1..];
                continue;
            }
            match after.find('}') {
                Some(end) if is_identifier(&after[..end]) => {
                    if !plain.is_empty() {
                        segments.push(Segment::Text(std::mem::take(&mut plain)));
                    }
                    segments.push(Segment::Var(after[..end].to_owned()));
                    rest = &after[end + 1..];
                }
                _ => {
                    plain.push('{');
                    rest = after;
                }
            }
        }
        plain.push_str(rest);
        if !plain.is_empty() {
            segments.push(Segment::Text(plain));
        }
        Ok(Self(segments))
    }

    /// 换成实际内容。`strict` 时 `{变量}` 不存在算错误（条件、设置变量、循环次数），
    /// 否则原样保留（命令、通知，和以前一样）；表达式里的变量不存在总是错误。
    /// 变量值里的控制字符（换行等）会被去掉。
    pub fn render(&self, scopes: &Scopes, strict: bool) -> Result<String, EvalError> {
        let mut out = String::new();
        for segment in &self.0 {
            match segment {
                Segment::Text(text) => out.push_str(text),
                Segment::Var(name) => match scopes.get(name) {
                    Some(value) => out.push_str(&sanitize(value)),
                    None if strict => {
                        return Err(EvalError::MissingVariable { name: name.clone() });
                    }
                    None => {
                        out.push('{');
                        out.push_str(name);
                        out.push('}');
                    }
                },
                Segment::Expr { source, expr } => {
                    out.push_str(&format_number(expr.eval(scopes, source)?));
                }
            }
        }
        Ok(out)
    }
}

/// 检查一段文字里的表达式写法。
pub fn check_syntax(text: &str) -> Result<(), SyntaxError> {
    Template::parse(text).map(|_| ())
}

/// 解析并替换；写法错误按 [`EvalError::Invalid`] 处理。
pub fn render(text: &str, scopes: &Scopes, strict: bool) -> Result<String, EvalError> {
    Template::parse(text)
        .map_err(|error| EvalError::Invalid { detail: error.to_string() })?
        .render(scopes, strict)
}

/// `{=` 之后找到配对的 `}`：表达式里的 `{变量}` 会让层数加一。
fn closing_brace(body: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (index, c) in body.char_indices() {
        match c {
            '{' => depth += 1,
            '}' if depth == 0 => return Some(index),
            '}' => depth -= 1,
            _ => {}
        }
    }
    None
}

// ---------------------------------------------------------------------------
// 数字
// ---------------------------------------------------------------------------

/// 去掉首尾空格后是 `12`、`-3`、`2.5` 这种形式才算数字（`+`、千分位、科学计数法都不算）。
pub fn parse_number(text: &str) -> Option<Decimal> {
    let text = text.trim();
    let digits = text.strip_prefix('-').unwrap_or(text);
    let (whole, fraction) = match digits.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (digits, None),
    };
    let all_digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    if !all_digits(whole) || fraction.is_some_and(|part| !all_digits(part)) {
        return None;
    }
    Decimal::from_str_exact(text).ok()
}

/// 保留 6 位小数、去掉末尾的 0，整数不带小数点。`normalize` 同时把 -0 变成 0。
pub fn format_number(value: Decimal) -> String {
    value
        .round_dp_with_strategy(DECIMAL_PLACES, RoundingStrategy::MidpointAwayFromZero)
        .normalize()
        .to_string()
}

// ---------------------------------------------------------------------------
// 表达式
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Function {
    Floor,
    Round,
    Ceil,
}

#[derive(Debug, Clone, PartialEq)]
enum Expr {
    Number(Decimal),
    Var(String),
    Neg(Box<Expr>),
    Binary(BinaryOp, Box<Expr>, Box<Expr>),
    Call(Function, Box<Expr>),
}

impl Expr {
    fn eval(&self, scopes: &Scopes, source: &str) -> Result<Decimal, EvalError> {
        let overflow = || EvalError::Overflow { expression: source.to_owned() };
        match self {
            Self::Number(value) => Ok(*value),
            Self::Var(name) => {
                let value = scopes
                    .get(name)
                    .ok_or_else(|| EvalError::MissingVariable { name: name.clone() })?;
                parse_number(value).ok_or_else(|| EvalError::NotANumber {
                    name: name.clone(),
                    value: sanitize(value),
                })
            }
            Self::Neg(inner) => Ok(-inner.eval(scopes, source)?),
            Self::Binary(op, left, right) => {
                let left = left.eval(scopes, source)?;
                let right = right.eval(scopes, source)?;
                if matches!(op, BinaryOp::Div | BinaryOp::Rem) && right.is_zero() {
                    return Err(EvalError::DivideByZero { expression: source.to_owned() });
                }
                match op {
                    BinaryOp::Add => left.checked_add(right),
                    BinaryOp::Sub => left.checked_sub(right),
                    BinaryOp::Mul => left.checked_mul(right),
                    BinaryOp::Div => left.checked_div(right),
                    BinaryOp::Rem => left.checked_rem(right),
                }
                .ok_or_else(overflow)
            }
            Self::Call(function, inner) => {
                let value = inner.eval(scopes, source)?;
                Ok(match function {
                    Function::Floor => value.floor(),
                    Function::Ceil => value.ceil(),
                    Function::Round => {
                        value.round_dp_with_strategy(0, RoundingStrategy::MidpointAwayFromZero)
                    }
                })
            }
        }
    }
}

/// 表达式解析：括号 → 取负号 → 乘、除、取余 → 加、减。
///
/// 解析、计算、释放都是递归的，树有多深就要多少层调用：括号、取负、函数的嵌套层数和
/// 加减乘除的个数都限制住，超长的输入不会把栈用完（`1+1+…+1` 每多一个加号树就深一层）。
struct Parser<'a> {
    source: &'a str,
    position: usize,
    /// 括号、取负、函数的嵌套层数。
    depth: usize,
    /// 已经读到的加减乘除个数。
    operators: usize,
}

/// 表达式里括号、取负、函数最多嵌套几层。
pub const MAX_NESTING: usize = 64;

/// 一个表达式里最多几个加减乘除。
pub const MAX_OPERATORS: usize = 256;

impl<'a> Parser<'a> {
    /// 出错时返回哪里不对。
    fn parse(source: &'a str) -> Result<Expr, String> {
        if source.is_empty() {
            return Err("empty expression".into());
        }
        let mut parser = Self {
            source,
            position: 0,
            depth: 0,
            operators: 0,
        };
        let expr = parser.sum()?;
        parser.skip_spaces();
        if parser.position < source.len() {
            return Err(parser.error("unexpected text"));
        }
        Ok(expr)
    }

    fn error(&self, what: &str) -> String {
        format!("{what} at {}", self.position)
    }

    fn rest(&self) -> &'a str {
        &self.source[self.position..]
    }

    fn skip_spaces(&mut self) {
        let trimmed = self.rest().trim_start();
        self.position = self.source.len() - trimmed.len();
    }

    fn eat(&mut self, c: char) -> bool {
        self.skip_spaces();
        if self.rest().starts_with(c) {
            self.position += c.len_utf8();
            true
        } else {
            false
        }
    }

    fn sum(&mut self) -> Result<Expr, String> {
        let mut left = self.product()?;
        loop {
            let op = if self.eat('+') {
                BinaryOp::Add
            } else if self.eat('-') {
                BinaryOp::Sub
            } else {
                return Ok(left);
            };
            self.count_operator()?;
            left = Expr::Binary(op, Box::new(left), Box::new(self.product()?));
        }
    }

    fn product(&mut self) -> Result<Expr, String> {
        let mut left = self.unary()?;
        loop {
            let op = if self.eat('*') {
                BinaryOp::Mul
            } else if self.eat('/') {
                BinaryOp::Div
            } else if self.eat('%') {
                BinaryOp::Rem
            } else {
                return Ok(left);
            };
            self.count_operator()?;
            left = Expr::Binary(op, Box::new(left), Box::new(self.unary()?));
        }
    }

    fn unary(&mut self) -> Result<Expr, String> {
        if self.eat('-') {
            self.enter()?;
            let inner = self.unary();
            self.depth -= 1;
            Ok(Expr::Neg(Box::new(inner?)))
        } else {
            self.primary()
        }
    }

    /// 进入一层括号、取负或函数；太深时报错。
    fn enter(&mut self) -> Result<(), String> {
        self.depth += 1;
        if self.depth > MAX_NESTING {
            return Err(self.error("nested too deeply"));
        }
        Ok(())
    }

    /// 又读到一个加减乘除；太多时报错。
    fn count_operator(&mut self) -> Result<(), String> {
        self.operators += 1;
        if self.operators > MAX_OPERATORS {
            return Err(self.error("too many operators"));
        }
        Ok(())
    }

    fn primary(&mut self) -> Result<Expr, String> {
        self.skip_spaces();
        if self.eat('(') {
            self.enter()?;
            let inner = self.sum();
            self.depth -= 1;
            let inner = inner?;
            if !self.eat(')') {
                return Err(self.error("missing `)`"));
            }
            return Ok(inner);
        }
        if self.eat('{') {
            let rest = self.rest();
            let end = rest.find('}').ok_or_else(|| self.error("missing `}`"))?;
            let name = &rest[..end];
            if !is_identifier(name) {
                return Err(self.error("bad variable name"));
            }
            self.position += end + 1;
            return Ok(Expr::Var(name.to_owned()));
        }
        let rest = self.rest();
        let digits = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(rest.len());
        if digits > 0 {
            let number = parse_number(&rest[..digits]).ok_or_else(|| self.error("bad number"))?;
            self.position += digits;
            return Ok(Expr::Number(number));
        }
        let letters = rest
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(rest.len());
        let function = match &rest[..letters] {
            "floor" => Function::Floor,
            "round" => Function::Round,
            "ceil" => Function::Ceil,
            "" => return Err(self.error("expected a number, variable or `(`")),
            _ => return Err(self.error("unknown function")),
        };
        self.position += letters;
        if !self.eat('(') {
            return Err(self.error("missing `(`"));
        }
        self.enter()?;
        let inner = self.sum();
        self.depth -= 1;
        let inner = inner?;
        if !self.eat(')') {
            return Err(self.error("missing `)`"));
        }
        Ok(Expr::Call(function, Box::new(inner)))
    }
}

// ---------------------------------------------------------------------------
// 条件
// ---------------------------------------------------------------------------

/// 一组条件的结果，以及实际判断过的每个条件（“全部满足”遇到不满足、“任一满足”遇到满足就停）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConditionOutcome {
    pub met: bool,
    pub checks: Vec<ConditionCheck>,
}

/// 判断一组条件（组里可以再有组）；用到不存在的变量、文字比大小都算错误。
pub fn evaluate(group: &ConditionGroup, scopes: &Scopes) -> Result<ConditionOutcome, EvalError> {
    let mut checks = Vec::new();
    let met = evaluate_group(group, scopes, &mut checks)?;
    Ok(ConditionOutcome { met, checks })
}

fn evaluate_group(
    group: &ConditionGroup,
    scopes: &Scopes,
    checks: &mut Vec<ConditionCheck>,
) -> Result<bool, EvalError> {
    for item in &group.items {
        let met = match item {
            ConditionItem::Condition(condition) => {
                let left = render(&condition.left, scopes, true)?;
                let right = render(&condition.right, scopes, true)?;
                let met = compare(&left, condition.op, &right)?;
                checks.push(ConditionCheck { left, op: condition.op, right, met });
                met
            }
            ConditionItem::Group(inner) => evaluate_group(inner, scopes, checks)?,
        };
        match group.join {
            ConditionJoin::All if !met => return Ok(false),
            ConditionJoin::Any if met => return Ok(true),
            _ => {}
        }
    }
    Ok(matches!(group.join, ConditionJoin::All))
}

fn compare(left: &str, op: CompareOp, right: &str) -> Result<bool, EvalError> {
    let ordering = match (parse_number(left), parse_number(right)) {
        (Some(left), Some(right)) => left.cmp(&right),
        _ => match op {
            CompareOp::Eq => return Ok(left == right),
            CompareOp::Ne => return Ok(left != right),
            _ => {
                return Err(EvalError::TextOrder {
                    left: left.to_owned(),
                    right: right.to_owned(),
                });
            }
        },
    };
    Ok(match op {
        CompareOp::Eq => ordering == Ordering::Equal,
        CompareOp::Ne => ordering != Ordering::Equal,
        CompareOp::Gt => ordering == Ordering::Greater,
        CompareOp::Lt => ordering == Ordering::Less,
        CompareOp::Ge => ordering != Ordering::Less,
        CompareOp::Le => ordering != Ordering::Greater,
    })
}

/// 循环次数：替换后必须是 1 到 200 的整数。
pub fn loop_times(text: &str, scopes: &Scopes) -> Result<u32, EvalError> {
    let value = render(text, scopes, true)?;
    loop_rounds(&value).ok_or(EvalError::LoopTimes { value })
}

/// 一段（已经替换过变量的）文字作为循环次数：1 到 200 的整数，否则为空。
/// 保存时检查直接写的次数、执行时检查算出来的次数都用这一份规则。
pub fn loop_rounds(value: &str) -> Option<u32> {
    parse_number(value)
        .filter(|number| number.fract().is_zero())
        .and_then(|number| number.to_u32())
        .filter(|times| (1..=LOOP_MAX_ROUNDS).contains(times))
}

#[cfg(test)]
mod tests {
    use sealantern_contract::automation::Condition;

    use super::*;

    fn scopes(pairs: &[(&str, &str)]) -> Scopes {
        Scopes::new(
            pairs
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
        )
    }

    fn eval(text: &str, scopes: &Scopes) -> Result<String, EvalError> {
        render(text, scopes, false)
    }

    #[test]
    fn variables_are_replaced_and_unknown_ones_kept_outside_strict_mode() {
        let vars = scopes(&[("player", "Steve\nop Alex")]);
        assert_eq!(eval("say hi {player}", &vars).unwrap(), "say hi Steveop Alex");
        assert_eq!(eval("say {unknown} {", &vars).unwrap(), "say {unknown} {");
        assert_eq!(
            render("{unknown}", &vars, true),
            Err(EvalError::MissingVariable { name: "unknown".into() })
        );
    }

    #[test]
    fn json_and_selectors_are_left_alone() {
        let vars = scopes(&[("n", "1")]);
        let json = r#"tellraw @a {"text":"hi","clickEvent":{"action":"run_command","value":"/x"}}"#;
        assert_eq!(eval(json, &vars).unwrap(), json);
        let selector = "kill @e[scores={kills=1..}]";
        assert_eq!(eval(selector, &vars).unwrap(), selector);
    }

    #[test]
    fn expressions_follow_precedence_and_use_exact_decimals() {
        let vars = scopes(&[("n", "3"), ("price", "0.1")]);
        assert_eq!(eval("{= 2 * {n} + 1}", &vars).unwrap(), "7");
        assert_eq!(eval("{= 2 * ({n} + 1)}", &vars).unwrap(), "8");
        assert_eq!(eval("{= -{n} - -1}", &vars).unwrap(), "-2");
        assert_eq!(eval("{= {price} + 0.2}", &vars).unwrap(), "0.3");
        assert_eq!(eval("{= 1 / 3}", &vars).unwrap(), "0.333333");
        assert_eq!(eval("{= 2 / 3}", &vars).unwrap(), "0.666667");
        assert_eq!(eval("{= 10 / 4}", &vars).unwrap(), "2.5");
        assert_eq!(eval("{= 6 / 2}", &vars).unwrap(), "3");
        assert_eq!(eval("{= 5.5 % 2}", &vars).unwrap(), "1.5");
        assert_eq!(eval("给 {= {n} * 2} 个", &vars).unwrap(), "给 6 个");
    }

    #[test]
    fn deep_nesting_is_an_error_not_a_crash() {
        assert!(check_syntax(&format!("{{= {}1}}", "(".repeat(100_000))).is_err());
        assert!(check_syntax(&format!("{{= {}1}}", "-".repeat(100_000))).is_err());
        assert!(check_syntax(&format!("{{= {}1{}}}", "(".repeat(10), ")".repeat(10))).is_ok());
        // 函数套函数也算嵌套
        let floors = |n: usize| format!("{{= {}1{}}}", "floor(".repeat(n), ")".repeat(n));
        assert!(check_syntax(&floors(100_000)).is_err());
        assert!(check_syntax(&floors(10)).is_ok());
        // 一长串加减乘除：每个运算符让树深一层，个数也有上限
        assert!(check_syntax(&format!("{{= 1{}}}", "+1".repeat(100_000))).is_err());
        assert!(check_syntax(&format!("{{= 1{}}}", "*1".repeat(100_000))).is_err());
        assert!(check_syntax(&format!("{{= 1{}}}", "+1".repeat(MAX_OPERATORS))).is_ok());
        assert!(check_syntax(&format!("{{= 1{}}}", "+1".repeat(MAX_OPERATORS + 1))).is_err());
    }

    #[test]
    fn rounding_functions() {
        let vars = scopes(&[]);
        assert_eq!(eval("{= round(2.5)} {= round(-2.5)} {= round(2.4)}", &vars).unwrap(), "3 -3 2");
        assert_eq!(eval("{= floor(2.7)} {= floor(-2.1)}", &vars).unwrap(), "2 -3");
        assert_eq!(eval("{= ceil(2.1)} {= ceil(-2.7)}", &vars).unwrap(), "3 -2");
    }

    #[test]
    fn evaluation_errors_name_the_problem() {
        let vars = scopes(&[("name", "abc")]);
        assert_eq!(
            eval("{= 2 * {name}}", &vars),
            Err(EvalError::NotANumber { name: "name".into(), value: "abc".into() })
        );
        assert_eq!(
            eval("{= {missing} + 1}", &vars),
            Err(EvalError::MissingVariable { name: "missing".into() })
        );
        assert_eq!(
            eval("{= 1 / (2 - 2)}", &vars),
            Err(EvalError::DivideByZero { expression: "1 / (2 - 2)".into() })
        );
        assert!(matches!(
            eval("{= 79228162514264337593543950335 * 2}", &vars),
            Err(EvalError::Overflow { .. })
        ));
    }

    #[test]
    fn variable_values_are_not_parsed_again() {
        let vars = scopes(&[("message", "{= 1 + 1}")]);
        assert_eq!(eval("say {message}", &vars).unwrap(), "say {= 1 + 1}");
    }

    #[test]
    fn syntax_errors_are_found_when_saving() {
        for bad in ["{= }", "{= 1 +}", "{= (1}", "{= 1 2}", "{= sqrt(4)}", "{= {a b}}", "{= 1"] {
            assert!(check_syntax(bad).is_err(), "{bad}");
        }
        assert!(check_syntax("say { not an expression }").is_ok());
    }

    #[test]
    fn numbers_are_plain_decimals() {
        for good in ["12", "-3", "2.5", " 7 "] {
            assert!(parse_number(good).is_some(), "{good}");
        }
        for bad in ["+4", "1,000", "1e3", "", "-", ".5", "5.", "abc"] {
            assert!(parse_number(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn formatted_numbers_have_no_trailing_zeros_or_negative_zero() {
        let number = |text: &str| Decimal::from_str_exact(text).unwrap();
        assert_eq!(format_number(number("2.500")), "2.5");
        assert_eq!(format_number(number("3.0")), "3");
        assert_eq!(format_number(number("-0.0000001")), "0");
        assert_eq!(format_number(number("0.1234567")), "0.123457");
    }

    fn condition(left: &str, op: CompareOp, right: &str) -> Condition {
        Condition {
            left: left.into(),
            op,
            right: right.into(),
        }
    }

    #[test]
    fn conditions_compare_numbers_by_value_and_text_exactly() {
        let vars = scopes(&[("n", "5"), ("player", "Steve")]);
        let group = |join, conditions: Vec<Condition>| ConditionGroup {
            join,
            items: conditions
                .into_iter()
                .map(ConditionItem::Condition)
                .collect(),
        };
        let all = group(
            ConditionJoin::All,
            vec![
                condition("{n}", CompareOp::Gt, "3"),
                condition("{n}", CompareOp::Eq, "5.0"),
                condition("{player}", CompareOp::Eq, "Steve"),
            ],
        );
        let outcome = evaluate(&all, &vars).unwrap();
        assert!(outcome.met);
        assert_eq!(outcome.checks.len(), 3);
        assert_eq!(outcome.checks[0].left, "5");

        // 文字区分大小写；“任一满足”遇到满足就停
        let any = group(
            ConditionJoin::Any,
            vec![
                condition("{player}", CompareOp::Eq, "steve"),
                condition("{n}", CompareOp::Le, "5"),
                condition("{missing}", CompareOp::Eq, "x"),
            ],
        );
        let outcome = evaluate(&any, &vars).unwrap();
        assert!(outcome.met);
        assert_eq!(
            outcome
                .checks
                .iter()
                .map(|check| check.met)
                .collect::<Vec<_>>(),
            [false, true]
        );

        let order = group(ConditionJoin::All, vec![condition("{player}", CompareOp::Gt, "A")]);
        assert_eq!(
            evaluate(&order, &vars),
            Err(EvalError::TextOrder { left: "Steve".into(), right: "A".into() })
        );
        let missing = group(ConditionJoin::All, vec![condition("{missing}", CompareOp::Eq, "")]);
        assert!(matches!(evaluate(&missing, &vars), Err(EvalError::MissingVariable { .. })));
    }

    #[test]
    fn groups_nest_with_their_own_join() {
        // {n} > 3 且（{player} = Alex 或 {player} = Steve）
        let vars = scopes(&[("n", "5"), ("player", "Steve")]);
        let either = ConditionGroup {
            join: ConditionJoin::Any,
            items: vec![
                ConditionItem::Condition(condition("{player}", CompareOp::Eq, "Alex")),
                ConditionItem::Condition(condition("{player}", CompareOp::Eq, "Steve")),
            ],
        };
        let mut both = ConditionGroup {
            join: ConditionJoin::All,
            items: vec![
                ConditionItem::Condition(condition("{n}", CompareOp::Gt, "3")),
                ConditionItem::Group(either),
            ],
        };
        let outcome = evaluate(&both, &vars).unwrap();
        assert!(outcome.met);
        assert_eq!(outcome.checks.len(), 3);

        // 外层不满足时就不再算子组
        both.items[0] = ConditionItem::Condition(condition("{n}", CompareOp::Lt, "3"));
        let outcome = evaluate(&both, &vars).unwrap();
        assert!(!outcome.met);
        assert_eq!(outcome.checks.len(), 1);
    }

    #[test]
    fn loop_times_must_be_a_whole_number_in_range() {
        let vars = scopes(&[("n", "4")]);
        assert_eq!(loop_times("20", &vars), Ok(20));
        assert_eq!(loop_times("{= {n} * 2}", &vars), Ok(8));
        assert_eq!(loop_times("{= {n} / 2}", &vars), Ok(2));
        assert_eq!(loop_times("3.0", &vars), Ok(3));
        for bad in ["0", "201", "2.5", "{= {n} / 3}", "abc", "-1"] {
            assert!(matches!(loop_times(bad, &vars), Err(EvalError::LoopTimes { .. })), "{bad}");
        }
    }

    #[test]
    fn set_updates_the_nearest_existing_variable_or_creates_a_local_one() {
        let mut vars = scopes(&[("sum", "0")]);
        vars.push(EventVariables::from([("i".to_owned(), "1".to_owned())]));
        vars.set("sum", "1".into());
        vars.set("local", "x".into());
        assert_eq!(vars.get("local"), Some("x"));
        vars.pop();
        assert_eq!(vars.get("sum"), Some("1"));
        assert_eq!(vars.get("local"), None);
        assert_eq!(vars.get("i"), None);
    }
}
