//! Node properties (ADR 0040): claims a node's contract makes about every call, checked by
//! `blokctl test --properties` against inputs generated from the contract's `input` schema.
//!
//! ```json
//! "properties": [
//!   { "name": "postings add up", "holds": "sum(output.postings[*].amount) == input.grossCents" },
//!   { "name": "fee never above gross", "when": "input.feeCents >= 0", "holds": "output.fee <= input.grossCents" },
//!   { "name": "never refuses a valid split", "holds": "true", "errors": "forbidden" }
//! ]
//! ```
//!
//! The expression language is small and closed, so a property means the same in all 13 handler
//! languages and nothing in it can run code: paths over `input` and `output` (`a.b`, `a[0]`,
//! `a[*].b` for every item), integer and decimal literals, strings, `true`/`false`/`null`,
//! arithmetic (`+ - * / %`, integer division on integers, overflow is an error), comparisons
//! (`== != < <= > >=`), `!`, `&&`, `||`, `=>` (implication), and the functions `sum`, `len`,
//! `min`, `max`, `abs`, `contains`, and `all`/`any`/`count(list, <predicate over it>)`.
//! A missing field reads as `null`; arithmetic or ordering on `null` is an evaluation error, and
//! an error fails the property (it never passes by accident).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};

/// One property a contract declares.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NodeProperty {
    pub name: String,
    /// The claim, over `input` and `output`.
    pub holds: String,
    /// Only inputs for which this holds (over `input` alone) are checked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
    /// Whether a declared error counts as a valid answer (`allowed`, the default) or breaks the
    /// property (`forbidden`).
    #[serde(default, skip_serializing_if = "ErrorPolicy::is_allowed")]
    pub errors: ErrorPolicy,
}

/// What a declared error means to a property.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ErrorPolicy {
    #[default]
    Allowed,
    Forbidden,
}

impl ErrorPolicy {
    pub const fn is_allowed(&self) -> bool {
        matches!(self, Self::Allowed)
    }
}

/// A parsed property expression.
#[derive(Debug, Clone, PartialEq)]
pub enum PropExpr {
    Lit(Value),
    Path(String, Vec<Segment>),
    Not(Box<PropExpr>),
    Neg(Box<PropExpr>),
    Binary(BinOp, Box<PropExpr>, Box<PropExpr>),
    Call(Func, Vec<PropExpr>),
}

/// One step of a path after its root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Segment {
    Key(String),
    Index(usize),
    /// `[*]`: every item of an array; the rest of the path applies to each.
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    Implies,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Func {
    Sum,
    Len,
    Min,
    Max,
    Abs,
    Contains,
    All,
    Any,
    Count,
}

impl Func {
    fn parse(name: &str) -> Option<(Self, usize)> {
        Some(match name {
            "sum" => (Self::Sum, 1),
            "len" => (Self::Len, 1),
            "min" => (Self::Min, 1),
            "max" => (Self::Max, 1),
            "abs" => (Self::Abs, 1),
            "contains" => (Self::Contains, 2),
            "all" => (Self::All, 2),
            "any" => (Self::Any, 2),
            "count" => (Self::Count, 2),
            _ => return None,
        })
    }

    const fn takes_predicate(self) -> bool {
        matches!(self, Self::All | Self::Any | Self::Count)
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Num(Value),
    Str(String),
    Ident(String),
    Op(&'static str),
}

const OPS: [&str; 23] = [
    "==", "!=", "<=", ">=", "&&", "||", "=>", "<", ">", "!", "+", "-", "*", "/", "%", "(", ")",
    "[", "]", ",", ".", "=", "&",
];

fn tokenize(text: &str) -> Result<Vec<Token>, String> {
    let chars: Vec<char> = text.chars().collect();
    let mut tokens = Vec::new();
    let mut at = 0;
    while at < chars.len() {
        let c = chars[at];
        if c.is_whitespace() {
            at += 1;
        } else if c.is_ascii_digit() {
            let (token, next) = read_number(&chars, at)?;
            tokens.push(token);
            at = next;
        } else if c == '\'' || c == '"' {
            let (token, next) = read_string(&chars, at)?;
            tokens.push(token);
            at = next;
        } else if c.is_ascii_alphabetic() || c == '_' {
            let start = at;
            while at < chars.len() && (chars[at].is_ascii_alphanumeric() || chars[at] == '_') {
                at += 1;
            }
            tokens.push(Token::Ident(chars[start..at].iter().collect()));
        } else {
            let op = OPS
                .iter()
                .find(|op| text_at(&chars, at, op))
                .filter(|op| **op != "=" && **op != "&")
                .ok_or_else(|| format!("unexpected `{c}` at {at}"))?;
            tokens.push(Token::Op(op));
            at += op.len();
        }
    }
    Ok(tokens)
}

fn text_at(chars: &[char], at: usize, op: &str) -> bool {
    op.chars()
        .enumerate()
        .all(|(i, c)| chars.get(at + i) == Some(&c))
}

fn read_number(chars: &[char], start: usize) -> Result<(Token, usize), String> {
    let mut at = start;
    while at < chars.len() && chars[at].is_ascii_digit() {
        at += 1;
    }
    let decimal = at + 1 < chars.len() && chars[at] == '.' && chars[at + 1].is_ascii_digit();
    if decimal {
        at += 1;
        while at < chars.len() && chars[at].is_ascii_digit() {
            at += 1;
        }
    }
    let raw: String = chars[start..at].iter().collect();
    let value = if decimal {
        raw.parse::<f64>()
            .ok()
            .and_then(Number::from_f64)
            .map(Value::Number)
    } else {
        raw.parse::<i64>().ok().map(Value::from)
    };
    let value = value.ok_or_else(|| format!("number `{raw}` is out of range"))?;
    Ok((Token::Num(value), at))
}

fn read_string(chars: &[char], start: usize) -> Result<(Token, usize), String> {
    let quote = chars[start];
    let mut out = String::new();
    let mut at = start + 1;
    while at < chars.len() {
        match chars[at] {
            '\\' if at + 1 < chars.len() => {
                out.push(chars[at + 1]);
                at += 2;
            }
            c if c == quote => return Ok((Token::Str(out), at + 1)),
            c => {
                out.push(c);
                at += 1;
            }
        }
    }
    Err(format!("string starting at {start} is not closed"))
}

/// Parses a property expression; the message names what is wrong.
pub fn parse_property(text: &str) -> Result<PropExpr, String> {
    let tokens = tokenize(text)?;
    let mut parser = Parser {
        tokens,
        at: 0,
        lambda_depth: 0,
        allow_output: true,
    };
    let expr = parser.implies()?;
    match parser.tokens.get(parser.at) {
        None => Ok(expr),
        Some(token) => Err(format!("unexpected {} after the expression", show(token))),
    }
}

/// Parses a `when` guard, which reads `input` only.
pub fn parse_guard(text: &str) -> Result<PropExpr, String> {
    let tokens = tokenize(text)?;
    let mut parser = Parser {
        tokens,
        at: 0,
        lambda_depth: 0,
        allow_output: false,
    };
    let expr = parser.implies()?;
    match parser.tokens.get(parser.at) {
        None => Ok(expr),
        Some(token) => Err(format!("unexpected {} after the expression", show(token))),
    }
}

/// Checks every property of a contract: names unique and not empty, `holds` and `when` parse.
pub fn validate_properties(properties: &[NodeProperty]) -> Result<(), String> {
    let mut seen = std::collections::BTreeSet::new();
    for property in properties {
        if property.name.trim().is_empty() {
            return Err("a property has an empty name".to_owned());
        }
        if !seen.insert(property.name.as_str()) {
            return Err(format!("property \"{}\" is declared twice", property.name));
        }
        parse_property(&property.holds)
            .map_err(|e| format!("property \"{}\": holds: {e}", property.name))?;
        if let Some(when) = &property.when {
            parse_guard(when).map_err(|e| format!("property \"{}\": when: {e}", property.name))?;
        }
    }
    Ok(())
}

fn show(token: &Token) -> String {
    match token {
        Token::Num(n) => format!("number {n}"),
        Token::Str(s) => format!("string '{s}'"),
        Token::Ident(i) => format!("`{i}`"),
        Token::Op(o) => format!("`{o}`"),
    }
}

struct Parser {
    tokens: Vec<Token>,
    at: usize,
    lambda_depth: usize,
    allow_output: bool,
}

impl Parser {
    fn peek_op(&self, op: &str) -> bool {
        matches!(self.tokens.get(self.at), Some(Token::Op(o)) if *o == op)
    }

    fn eat_op(&mut self, op: &str) -> bool {
        let found = self.peek_op(op);
        if found {
            self.at += 1;
        }
        found
    }

    fn expect_op(&mut self, op: &str) -> Result<(), String> {
        if self.eat_op(op) {
            return Ok(());
        }
        let found = self
            .tokens
            .get(self.at)
            .map_or_else(|| "the end".to_owned(), show);
        Err(format!("expected `{op}`, found {found}"))
    }

    fn implies(&mut self) -> Result<PropExpr, String> {
        let left = self.or()?;
        if self.eat_op("=>") {
            let right = self.implies()?;
            return Ok(binary(BinOp::Implies, left, right));
        }
        Ok(left)
    }

    fn or(&mut self) -> Result<PropExpr, String> {
        let mut left = self.and()?;
        while self.eat_op("||") {
            left = binary(BinOp::Or, left, self.and()?);
        }
        Ok(left)
    }

    fn and(&mut self) -> Result<PropExpr, String> {
        let mut left = self.not()?;
        while self.eat_op("&&") {
            left = binary(BinOp::And, left, self.not()?);
        }
        Ok(left)
    }

    fn not(&mut self) -> Result<PropExpr, String> {
        if self.eat_op("!") {
            return Ok(PropExpr::Not(Box::new(self.not()?)));
        }
        self.compare()
    }

    fn compare(&mut self) -> Result<PropExpr, String> {
        let left = self.additive()?;
        let ops = [
            ("==", BinOp::Eq),
            ("!=", BinOp::Ne),
            ("<=", BinOp::Le),
            (">=", BinOp::Ge),
            ("<", BinOp::Lt),
            (">", BinOp::Gt),
        ];
        for (text, op) in ops {
            if self.eat_op(text) {
                return Ok(binary(op, left, self.additive()?));
            }
        }
        Ok(left)
    }

    fn additive(&mut self) -> Result<PropExpr, String> {
        let mut left = self.multiplicative()?;
        loop {
            if self.eat_op("+") {
                left = binary(BinOp::Add, left, self.multiplicative()?);
            } else if self.eat_op("-") {
                left = binary(BinOp::Sub, left, self.multiplicative()?);
            } else {
                return Ok(left);
            }
        }
    }

    fn multiplicative(&mut self) -> Result<PropExpr, String> {
        let mut left = self.unary()?;
        loop {
            let op = if self.eat_op("*") {
                BinOp::Mul
            } else if self.eat_op("/") {
                BinOp::Div
            } else if self.eat_op("%") {
                BinOp::Rem
            } else {
                return Ok(left);
            };
            left = binary(op, left, self.unary()?);
        }
    }

    fn unary(&mut self) -> Result<PropExpr, String> {
        if self.eat_op("-") {
            return Ok(PropExpr::Neg(Box::new(self.unary()?)));
        }
        if self.eat_op("!") {
            return Ok(PropExpr::Not(Box::new(self.unary()?)));
        }
        self.primary()
    }

    fn primary(&mut self) -> Result<PropExpr, String> {
        let token = self
            .tokens
            .get(self.at)
            .cloned()
            .ok_or_else(|| "the expression ends too early".to_owned())?;
        self.at += 1;
        match token {
            Token::Num(n) => Ok(PropExpr::Lit(n)),
            Token::Str(s) => Ok(PropExpr::Lit(Value::String(s))),
            Token::Op("(") => {
                let inner = self.implies()?;
                self.expect_op(")")?;
                Ok(inner)
            }
            Token::Ident(name) => self.named(name),
            other @ Token::Op(_) => Err(format!("unexpected {}", show(&other))),
        }
    }

    fn named(&mut self, name: String) -> Result<PropExpr, String> {
        match name.as_str() {
            "true" => return Ok(PropExpr::Lit(Value::Bool(true))),
            "false" => return Ok(PropExpr::Lit(Value::Bool(false))),
            "null" => return Ok(PropExpr::Lit(Value::Null)),
            _ => {}
        }
        if self.peek_op("(") {
            return self.call(&name);
        }
        let known = match name.as_str() {
            "input" => true,
            "output" => self.allow_output,
            "it" => self.lambda_depth > 0,
            _ => false,
        };
        if !known {
            return Err(unknown_name(&name));
        }
        Ok(PropExpr::Path(name, self.segments()?))
    }

    fn segments(&mut self) -> Result<Vec<Segment>, String> {
        let mut segments = Vec::new();
        loop {
            if self.eat_op(".") {
                match self.tokens.get(self.at).cloned() {
                    Some(Token::Ident(key)) => segments.push(Segment::Key(key)),
                    _ => return Err("expected a field name after `.`".to_owned()),
                }
                self.at += 1;
            } else if self.eat_op("[") {
                segments.push(self.index()?);
                self.expect_op("]")?;
            } else {
                return Ok(segments);
            }
        }
    }

    fn index(&mut self) -> Result<Segment, String> {
        if self.eat_op("*") {
            return Ok(Segment::All);
        }
        match self.tokens.get(self.at).cloned() {
            Some(Token::Num(n)) => {
                self.at += 1;
                n.as_u64()
                    .and_then(|i| usize::try_from(i).ok())
                    .map(Segment::Index)
                    .ok_or_else(|| format!("index {n} must be a whole number"))
            }
            Some(Token::Str(key)) => {
                self.at += 1;
                Ok(Segment::Key(key))
            }
            _ => Err("expected `*`, an index or a quoted key inside `[]`".to_owned()),
        }
    }

    fn call(&mut self, name: &str) -> Result<PropExpr, String> {
        let (func, arity) =
            Func::parse(name).ok_or_else(|| format!("unknown function `{name}`"))?;
        self.expect_op("(")?;
        let mut args = vec![self.implies()?];
        while self.eat_op(",") {
            if func.takes_predicate() && args.len() == 1 {
                self.lambda_depth += 1;
                let predicate = self.implies();
                self.lambda_depth -= 1;
                args.push(predicate?);
            } else {
                args.push(self.implies()?);
            }
        }
        self.expect_op(")")?;
        if args.len() != arity {
            return Err(format!(
                "{name} takes {arity} argument(s), got {}",
                args.len()
            ));
        }
        Ok(PropExpr::Call(func, args))
    }
}

fn unknown_name(name: &str) -> String {
    match name {
        "output" => "`when` reads `input` only".to_owned(),
        "it" => "`it` is only defined inside all, any or count".to_owned(),
        _ => format!("unknown name `{name}` (paths start with input or output)"),
    }
}

fn binary(op: BinOp, left: PropExpr, right: PropExpr) -> PropExpr {
    PropExpr::Binary(op, Box::new(left), Box::new(right))
}

/// What an expression reads: the call's `input` and `output`, and `it` inside a predicate.
#[derive(Debug, Clone, Copy)]
pub struct PropScope<'a> {
    pub input: &'a Value,
    pub output: &'a Value,
    pub it: Option<&'a Value>,
}

/// Evaluates an expression to a JSON value.
pub fn eval_property(expr: &PropExpr, scope: PropScope<'_>) -> Result<Value, String> {
    match expr {
        PropExpr::Lit(value) => Ok(value.clone()),
        PropExpr::Path(root, segments) => {
            let base = match root.as_str() {
                "input" => scope.input,
                "output" => scope.output,
                _ => scope.it.unwrap_or(&Value::Null),
            };
            Ok(walk(base, segments))
        }
        PropExpr::Not(inner) => Ok(Value::Bool(!truth(&eval_property(inner, scope)?)?)),
        PropExpr::Neg(inner) => arith(BinOp::Sub, &Value::from(0), &eval_property(inner, scope)?),
        PropExpr::Binary(op, left, right) => eval_binary(*op, left, right, scope),
        PropExpr::Call(func, args) => eval_call(*func, args, scope),
    }
}

/// Evaluates an expression that must answer `true` or `false`.
pub fn eval_bool(expr: &PropExpr, scope: PropScope<'_>) -> Result<bool, String> {
    truth(&eval_property(expr, scope)?)
}

fn truth(value: &Value) -> Result<bool, String> {
    value
        .as_bool()
        .ok_or_else(|| format!("expected true or false, got {value}"))
}

fn walk(base: &Value, segments: &[Segment]) -> Value {
    let Some((first, rest)) = segments.split_first() else {
        return base.clone();
    };
    match (first, base) {
        (Segment::Key(key), Value::Object(map)) => {
            map.get(key).map_or(Value::Null, |v| walk(v, rest))
        }
        (Segment::Index(i), Value::Array(items)) => {
            items.get(*i).map_or(Value::Null, |v| walk(v, rest))
        }
        (Segment::All, Value::Array(items)) => {
            Value::Array(items.iter().map(|item| walk(item, rest)).collect())
        }
        _ => Value::Null,
    }
}

fn eval_binary(
    op: BinOp,
    left: &PropExpr,
    right: &PropExpr,
    scope: PropScope<'_>,
) -> Result<Value, String> {
    match op {
        BinOp::And => Ok(Value::Bool(
            eval_bool(left, scope)? && eval_bool(right, scope)?,
        )),
        BinOp::Or => Ok(Value::Bool(
            eval_bool(left, scope)? || eval_bool(right, scope)?,
        )),
        BinOp::Implies => Ok(Value::Bool(
            !eval_bool(left, scope)? || eval_bool(right, scope)?,
        )),
        _ => {
            let a = eval_property(left, scope)?;
            let b = eval_property(right, scope)?;
            match op {
                BinOp::Eq => Ok(Value::Bool(same(&a, &b))),
                BinOp::Ne => Ok(Value::Bool(!same(&a, &b))),
                BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => order(op, &a, &b),
                _ => arith(op, &a, &b),
            }
        }
    }
}

/// A number as an exact integer when it is one, else as a decimal.
#[derive(Debug, Clone, Copy)]
enum Num {
    Int(i128),
    Dec(f64),
}

fn num(value: &Value) -> Option<Num> {
    let n = value.as_number()?;
    if let Some(i) = n.as_i64() {
        return Some(Num::Int(i128::from(i)));
    }
    if let Some(u) = n.as_u64() {
        return Some(Num::Int(i128::from(u)));
    }
    n.as_f64().map(Num::Dec)
}

#[allow(clippy::cast_precision_loss)]
fn as_dec(n: Num) -> f64 {
    match n {
        Num::Int(i) => i as f64,
        Num::Dec(d) => d,
    }
}

fn from_num(n: Num) -> Result<Value, String> {
    match n {
        Num::Int(i) => i64::try_from(i)
            .map(Value::from)
            .map_err(|_| format!("{i} does not fit in 64 bits")),
        Num::Dec(d) => Number::from_f64(d)
            .map(Value::Number)
            .ok_or_else(|| "the result is not a finite number".to_owned()),
    }
}

fn same(a: &Value, b: &Value) -> bool {
    match (num(a), num(b)) {
        (Some(Num::Int(x)), Some(Num::Int(y))) => x == y,
        (Some(x), Some(y)) => (as_dec(x) - as_dec(y)).abs() < f64::EPSILON,
        _ => match (a, b) {
            (Value::Array(xs), Value::Array(ys)) => {
                xs.len() == ys.len() && xs.iter().zip(ys).all(|(x, y)| same(x, y))
            }
            (Value::Object(xs), Value::Object(ys)) => {
                xs.len() == ys.len()
                    && xs
                        .iter()
                        .all(|(k, x)| ys.get(k).is_some_and(|y| same(x, y)))
            }
            _ => a == b,
        },
    }
}

fn order(op: BinOp, a: &Value, b: &Value) -> Result<Value, String> {
    let ordering = match (num(a), num(b), a, b) {
        (Some(Num::Int(x)), Some(Num::Int(y)), _, _) => x.cmp(&y),
        (Some(x), Some(y), _, _) => as_dec(x)
            .partial_cmp(&as_dec(y))
            .ok_or_else(|| "cannot order these numbers".to_owned())?,
        (_, _, Value::String(x), Value::String(y)) => x.cmp(y),
        _ => return Err(format!("cannot order {a} and {b}")),
    };
    Ok(Value::Bool(match op {
        BinOp::Lt => ordering.is_lt(),
        BinOp::Le => ordering.is_le(),
        BinOp::Gt => ordering.is_gt(),
        _ => ordering.is_ge(),
    }))
}

fn arith(op: BinOp, a: &Value, b: &Value) -> Result<Value, String> {
    let (Some(x), Some(y)) = (num(a), num(b)) else {
        return Err(format!("arithmetic needs numbers, got {a} and {b}"));
    };
    match (x, y) {
        (Num::Int(x), Num::Int(y)) => int_arith(op, x, y).map(Num::Int).and_then(from_num),
        _ => from_num(Num::Dec(dec_arith(op, as_dec(x), as_dec(y))?)),
    }
}

fn int_arith(op: BinOp, x: i128, y: i128) -> Result<i128, String> {
    let result = match op {
        BinOp::Add => x.checked_add(y),
        BinOp::Sub => x.checked_sub(y),
        BinOp::Mul => x.checked_mul(y),
        BinOp::Div if y == 0 => return Err("division by zero".to_owned()),
        BinOp::Div => x.checked_div(y),
        BinOp::Rem if y == 0 => return Err("remainder by zero".to_owned()),
        _ => x.checked_rem(y),
    };
    result.ok_or_else(|| "integer overflow".to_owned())
}

fn dec_arith(op: BinOp, x: f64, y: f64) -> Result<f64, String> {
    match op {
        BinOp::Add => Ok(x + y),
        BinOp::Sub => Ok(x - y),
        BinOp::Mul => Ok(x * y),
        _ if y == 0.0 => Err("division by zero".to_owned()),
        BinOp::Div => Ok(x / y),
        _ => Ok(x % y),
    }
}

fn eval_call(func: Func, args: &[PropExpr], scope: PropScope<'_>) -> Result<Value, String> {
    let (Some(head), tail) = (args.first(), args.get(1)) else {
        return Err("a function needs an argument".to_owned());
    };
    let first = eval_property(head, scope)?;
    let second = || tail.ok_or_else(|| "a function needs a second argument".to_owned());
    match func {
        Func::Sum => list(&first, "sum")?
            .iter()
            .try_fold(Value::from(0), |acc, item| arith(BinOp::Add, &acc, item)),
        Func::Len => length(&first),
        Func::Min | Func::Max => extreme(func, list(&first, "min/max")?),
        Func::Abs => match num(&first) {
            Some(Num::Int(i)) => from_num(Num::Int(i.abs())),
            Some(Num::Dec(d)) => from_num(Num::Dec(d.abs())),
            None => Err(format!("abs needs a number, got {first}")),
        },
        Func::Contains => {
            let needle = eval_property(second()?, scope)?;
            contains(&first, &needle)
        }
        Func::All | Func::Any | Func::Count => quantify(func, &first, second()?, scope),
    }
}

fn list<'v>(value: &'v Value, name: &str) -> Result<&'v Vec<Value>, String> {
    value
        .as_array()
        .ok_or_else(|| format!("{name} needs a list, got {value}"))
}

fn length(value: &Value) -> Result<Value, String> {
    let n = match value {
        Value::Array(items) => items.len(),
        Value::String(text) => text.chars().count(),
        Value::Object(map) => map.len(),
        other => {
            return Err(format!(
                "len needs a list, a string or an object, got {other}"
            ));
        }
    };
    Ok(Value::from(n))
}

fn extreme(func: Func, items: &[Value]) -> Result<Value, String> {
    let mut best: Option<&Value> = None;
    for item in items {
        let replace = match best {
            None => true,
            Some(current) => {
                let op = if func == Func::Min {
                    BinOp::Lt
                } else {
                    BinOp::Gt
                };
                order(op, item, current)? == Value::Bool(true)
            }
        };
        if replace {
            best = Some(item);
        }
    }
    Ok(best.cloned().unwrap_or(Value::Null))
}

fn contains(haystack: &Value, needle: &Value) -> Result<Value, String> {
    match (haystack, needle) {
        (Value::Array(items), _) => Ok(Value::Bool(items.iter().any(|i| same(i, needle)))),
        (Value::String(text), Value::String(part)) => Ok(Value::Bool(text.contains(part.as_str()))),
        (Value::Object(map), Value::String(key)) => Ok(Value::Bool(map.contains_key(key))),
        _ => Err(format!("contains cannot look for {needle} in {haystack}")),
    }
}

fn quantify(
    func: Func,
    items: &Value,
    predicate: &PropExpr,
    scope: PropScope<'_>,
) -> Result<Value, String> {
    let mut hits = 0_usize;
    for item in list(items, "all/any/count")? {
        let inner = PropScope {
            it: Some(item),
            ..scope
        };
        if eval_bool(predicate, inner)? {
            hits += 1;
            if func == Func::Any {
                return Ok(Value::Bool(true));
            }
        } else if func == Func::All {
            return Ok(Value::Bool(false));
        }
    }
    Ok(match func {
        Func::All => Value::Bool(true),
        Func::Any => Value::Bool(false),
        _ => Value::from(hits),
    })
}

/// How one call fared against one property.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Holds,
    /// The input is outside the property (`when` is false).
    NotApplicable,
    /// The engine refused the generated input (`invalid_input`): it says nothing either way.
    Discarded,
    Broken(String),
}

/// What a node answered to one call: its output, or the code and message of its error.
#[derive(Debug, Clone, Copy)]
pub enum Answer<'a> {
    Output(&'a Value),
    Error { code: &'a str, message: &'a str },
}

/// Judges one answer of a node against one property. `declared` says whether an error code is
/// one the contract declares; any other error (`unexpected`, `invalid_output`, `timeout`, ...)
/// breaks every property, since the node left its contract.
pub fn judge(
    property: &NodeProperty,
    input: &Value,
    answer: Answer<'_>,
    declared: impl Fn(&str) -> bool,
) -> Verdict {
    if let Answer::Error {
        code: "invalid_input",
        ..
    } = answer
    {
        return Verdict::Discarded;
    }
    let empty = Value::Null;
    let guard_scope = PropScope {
        input,
        output: &empty,
        it: None,
    };
    if let Some(when) = &property.when {
        match parse_guard(when).and_then(|g| eval_bool(&g, guard_scope)) {
            Ok(true) => {}
            Ok(false) => return Verdict::NotApplicable,
            Err(e) => return Verdict::Broken(format!("when: {e}")),
        }
    }
    match answer {
        Answer::Error { code, message } if !declared(code) => Verdict::Broken(format!(
            "the node failed with an undeclared error [{code}] {message}"
        )),
        Answer::Error { code, .. } if property.errors == ErrorPolicy::Forbidden => Verdict::Broken(
            format!("the node answered error `{code}`, which this property forbids"),
        ),
        Answer::Error { .. } => Verdict::Holds,
        Answer::Output(output) => {
            let scope = PropScope {
                input,
                output,
                it: None,
            };
            match parse_property(&property.holds).and_then(|e| eval_bool(&e, scope)) {
                Ok(true) => Verdict::Holds,
                Ok(false) => Verdict::Broken("does not hold".to_owned()),
                Err(e) => Verdict::Broken(format!("could not be evaluated: {e}")),
            }
        }
    }
}

/// An empty JSON object, the input of a node whose schema declares nothing.
pub fn empty_object() -> Value {
    Value::Object(Map::new())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn holds(text: &str, input: &Value, output: &Value) -> Result<bool, String> {
        let expr = parse_property(text)?;
        eval_bool(
            &expr,
            PropScope {
                input,
                output,
                it: None,
            },
        )
    }

    #[test]
    fn sums_and_compares_the_split_postings() {
        let input = json!({ "grossCents": 1000 });
        let output =
            json!({ "postings": [{ "amount": 700 }, { "amount": 250 }, { "amount": 50 }] });
        let law = "sum(output.postings[*].amount) == input.grossCents";
        assert_eq!(holds(law, &input, &output), Ok(true));
        let short = json!({ "postings": [{ "amount": 700 }] });
        assert_eq!(holds(law, &input, &short), Ok(false));
    }

    #[test]
    fn precedence_implication_and_predicates() {
        let input = json!({ "a": 2, "items": [1, 2, 3] });
        let out = json!({});
        assert_eq!(holds("1 + 2 * 3 == 7", &input, &out), Ok(true));
        assert_eq!(
            holds("-(1 - 3) == 2 && 7 / 2 == 3 && 7 % 2 == 1", &input, &out),
            Ok(true)
        );
        assert_eq!(holds("input.a > 5 => false", &input, &out), Ok(true));
        assert_eq!(holds("all(input.items, it > 0)", &input, &out), Ok(true));
        assert_eq!(holds("any(input.items, it > 2)", &input, &out), Ok(true));
        assert_eq!(
            holds("count(input.items, it >= 2) == 2", &input, &out),
            Ok(true)
        );
        assert_eq!(
            holds(
                "len(input.items) == 3 && max(input.items) == 3",
                &input,
                &out
            ),
            Ok(true)
        );
        assert_eq!(
            holds(
                "contains(input.items, 2) && !contains('abc', 'z')",
                &input,
                &out
            ),
            Ok(true)
        );
        assert_eq!(holds("input.missing == null", &input, &out), Ok(true));
        assert_eq!(holds("1 == 1.0 && 0.5 < 1", &input, &out), Ok(true));
    }

    #[test]
    fn errors_never_pass_by_accident() {
        let v = json!({});
        assert!(holds("input.missing + 1 == 1", &v, &v).is_err());
        assert!(holds("1 / 0 == 0", &v, &v).is_err());
        assert!(holds("9223372036854775807 + 1 > 0", &v, &v).is_err());
        assert!(holds("input", &v, &v).is_err());
    }

    #[test]
    fn parse_errors_name_the_problem() {
        assert!(parse_property("foo.bar == 1").is_err_and(|e| e.contains("unknown name")));
        assert!(parse_property("it > 1").is_err_and(|e| e.contains("`it`")));
        assert!(parse_property("sum(1, 2)").is_err_and(|e| e.contains("takes 1")));
        assert!(parse_property("nope(1)").is_err_and(|e| e.contains("unknown function")));
        assert!(parse_property("1 ==").is_err());
        assert!(parse_property("input.a = 1").is_err());
        assert!(parse_guard("output.a > 1").is_err_and(|e| e.contains("input")));
    }

    #[test]
    fn validation_refuses_duplicates_and_bad_syntax() {
        let property = |name: &str, holds: &str| NodeProperty {
            name: name.to_owned(),
            holds: holds.to_owned(),
            when: None,
            errors: ErrorPolicy::Allowed,
        };
        assert!(validate_properties(&[property("a", "true"), property("b", "1 < 2")]).is_ok());
        let twice = validate_properties(&[property("a", "true"), property("a", "true")]);
        assert!(twice.is_err_and(|e| e.contains("twice")));
        let bad = validate_properties(&[property("a", "input.x ===")]);
        assert!(bad.is_err_and(|e| e.contains("\"a\": holds")));
    }

    #[test]
    fn judging_answers() {
        let mut property = NodeProperty {
            name: "positive".to_owned(),
            holds: "output.n > 0".to_owned(),
            when: Some("input.go == true".to_owned()),
            errors: ErrorPolicy::Allowed,
        };
        let declared = |code: &str| code == "nope";
        let go = json!({ "go": true });
        let ok = json!({ "n": 1 });
        let bad = json!({ "n": 0 });
        assert_eq!(
            judge(&property, &go, Answer::Output(&ok), declared),
            Verdict::Holds
        );
        assert!(matches!(
            judge(&property, &go, Answer::Output(&bad), declared),
            Verdict::Broken(_)
        ));
        assert_eq!(
            judge(
                &property,
                &json!({ "go": false }),
                Answer::Output(&bad),
                declared
            ),
            Verdict::NotApplicable
        );
        let refused = Answer::Error {
            code: "invalid_input",
            message: "",
        };
        assert_eq!(judge(&property, &go, refused, declared), Verdict::Discarded);
        let nope = Answer::Error {
            code: "nope",
            message: "",
        };
        assert_eq!(judge(&property, &go, nope, declared), Verdict::Holds);
        let boom = Answer::Error {
            code: "unexpected",
            message: "boom",
        };
        assert!(matches!(
            judge(&property, &go, boom, declared),
            Verdict::Broken(_)
        ));
        property.errors = ErrorPolicy::Forbidden;
        assert!(matches!(
            judge(&property, &go, nope, declared),
            Verdict::Broken(_)
        ));
    }
}

/// Kani proofs (BLOK-101): `scripts/verify-kani.sh`.
#[cfg(kani)]
mod kani_proofs {
    use super::*;

    /// Integer `+` and `-` in a property are exact on every pair of JSON integers (`i64`): the
    /// result is the mathematical one, never a wrapped number, an error or a panic. (`*` of two
    /// `i64` is below 2^126 and fits `i128` by arithmetic; a 128-bit multiplier is beyond what the
    /// solver finishes here.)
    #[kani::proof]
    fn integer_arithmetic_is_exact_or_refused() {
        let a: i64 = kani::any();
        let b: i64 = kani::any();
        let add: bool = kani::any();
        let (op, exact) = if add {
            (BinOp::Add, i128::from(a) + i128::from(b))
        } else {
            (BinOp::Sub, i128::from(a) - i128::from(b))
        };
        match int_arith(op, i128::from(a), i128::from(b)) {
            Ok(result) => assert!(result == exact),
            Err(_) => unreachable!("i64 operands never overflow i128"),
        }
    }

    /// Division and remainder never panic, by zero or at `i128::MIN / -1`, for every dividend
    /// and the divisors where they could (a 128-bit divider for every divisor is beyond what the
    /// solver finishes in minutes).
    #[kani::proof]
    fn division_never_panics() {
        let x: i128 = kani::any();
        let y: i128 = kani::any();
        kani::assume((-2..=2).contains(&y));
        let rem: bool = kani::any();
        let op = if rem { BinOp::Rem } else { BinOp::Div };
        if let Ok(q) = int_arith(op, x, y) {
            assert!(y != 0);
            if !rem {
                assert!(q.checked_mul(y).is_some());
            }
        }
    }
}
