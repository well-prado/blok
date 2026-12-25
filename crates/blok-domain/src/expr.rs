//! Pure expression parser & evaluator for `${a.b.c}` paths, templates, and conditions.
//!
//! No code is ever evaluated. Distinguishes absent fields from explicit `null` (`Lookup::Absent`).

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};

use regex::Regex;
use serde_json::{Map, Number, Value};

use crate::error::BlokError;
use crate::schema::{format_json_value, json_strict_eq};

static NUMBER_LITERAL_RE: LazyLock<Regex> = LazyLock::new(|| {
    #[allow(clippy::expect_used)]
    Regex::new(r"^-?\d+(\.\d+)?$").expect("static number literal regex is valid")
});

/// One piece of a template string: literal text or a `${a.b.c}` reference path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TemplatePart {
    Literal(String),
    Path(Vec<String>),
}

/// Comparison operator supported in workflow `if` conditions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConditionOp {
    Eq,
    Ne,
    Gt,
    Gte,
    Lt,
    Lte,
}

impl ConditionOp {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "==" => Some(Self::Eq),
            "!=" => Some(Self::Ne),
            ">" => Some(Self::Gt),
            ">=" => Some(Self::Gte),
            "<" => Some(Self::Lt),
            "<=" => Some(Self::Lte),
            _ => None,
        }
    }

    pub const fn is_ordered(self) -> bool {
        matches!(self, Self::Gt | Self::Gte | Self::Lt | Self::Lte)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ConditionRhs {
    Path(Vec<String>),
    Value(Value),
}

/// One comparison of a workflow condition: either a boolean `${path}` or `${path} <op> <rhs>`.
#[derive(Debug, Clone, PartialEq)]
pub struct Condition {
    pub left: Vec<String>,
    pub op: Option<ConditionOp>,
    pub right: Option<ConditionRhs>,
}

/// A workflow condition: comparisons joined by `&&`, `||`, `!` and parentheses, as in
/// `${order.paid} && (${order.total} > 1000 || ${auth.subject} == 'admin')`.
#[derive(Debug, Clone, PartialEq)]
pub enum ConditionExpr {
    /// One comparison and its text, which messages quote.
    Compare(String, Condition),
    Not(Box<ConditionExpr>),
    All(Vec<ConditionExpr>),
    Any(Vec<ConditionExpr>),
}

impl ConditionExpr {
    /// Every comparison of the condition, with its text, in the order written.
    pub fn comparisons(&self) -> Vec<(&str, &Condition)> {
        let mut out = Vec::new();
        self.collect(&mut out);
        out
    }

    fn collect<'c>(&'c self, out: &mut Vec<(&'c str, &'c Condition)>) {
        match self {
            Self::Compare(text, comparison) => out.push((text, comparison)),
            Self::Not(inner) => inner.collect(out),
            Self::All(items) | Self::Any(items) => items.iter().for_each(|item| item.collect(out)),
        }
    }
}

/// Explicit distinction between an absent field (omitted from object, lets defaults apply) and `null`.
#[derive(Debug, Clone, PartialEq)]
pub enum Lookup {
    Absent,
    Present(Value),
}

/// Runtime variable scope during workflow execution (`request`, `env`, `auth`, step outputs, `prev`, `item`, `error`).
/// Values are shared, never copied: `prev` and the step that wrote it hold one tree, and a child
/// scope holds its parent's trees.
#[derive(Debug, Clone, Default)]
pub struct Scope {
    entries: BTreeMap<String, Option<Arc<Value>>>,
}

impl Scope {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&mut self, key: impl Into<String>, value: Value) {
        self.entries.insert(key.into(), Some(Arc::new(value)));
    }

    /// Binds `key` to the value `from` holds, without copying it (`prev` after a step).
    pub fn alias(&mut self, key: impl Into<String>, from: &str) {
        let shared = self.entries.get(from).cloned().flatten();
        self.entries.insert(key.into(), shared);
    }

    /// Moves in every value `from`, a child of this scope, has and this one does not (a parallel
    /// branch's steps, the ones their `if` skipped included), but not its `prev`.
    pub fn adopt_new(&mut self, from: Scope) {
        for (key, value) in from.entries {
            if key != "prev" {
                self.entries.entry(key).or_insert(value);
            }
        }
    }

    /// Marks a root key as explicitly unavailable (e.g. `prev` before any step or after `parallel`).
    pub fn clear_root(&mut self, key: impl Into<String>) {
        self.entries.insert(key.into(), None);
    }

    /// Marks `key` as a step its `if` skipped: reading it is absent, not an error, so a key of an
    /// object `result` that reads it is left out.
    pub fn skip(&mut self, key: &str) {
        self.entries.insert(key.to_owned(), None);
    }

    pub fn get_root(&self, key: &str) -> Option<&Value> {
        self.entries.get(key).and_then(Option::as_deref)
    }

    /// The scope's value for `key`, for a caller done with the scope: moved out, copied only when
    /// something else (an undo's scope) still holds it.
    pub fn into_root(mut self, key: &str) -> Option<Value> {
        let value = self.entries.remove(key).flatten()?;
        drop(self);
        Some(Arc::try_unwrap(value).unwrap_or_else(|shared| (*shared).clone()))
    }

    /// Creates a child scope inheriting all current bindings without mutating the parent.
    pub fn child(&self) -> Self {
        self.clone()
    }
}

/// Letters, digits, `-` and `_`, at least one. By hand, as the parsers below: a run parses every
/// template and condition it meets, and a regex cost more than reading the values (BLOK-257).
fn is_word(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Parses the inside of `${...}` into path segments: names joined by dots, and a name with other
/// characters in brackets and quotes, as in `request.query['page[size]']` (BLOK-305).
pub fn parse_path(inside: &str) -> Result<Vec<String>, String> {
    let trimmed = inside.trim();
    if trimmed.split('.').all(is_word) {
        return Ok(trimmed.split('.').map(str::to_owned).collect());
    }
    quoted_path(trimmed).ok_or_else(|| {
        format!(
            "\"${{{inside}}}\" is not a path. Only a path such as ${{order.items}} can go inside ${{ }}; a name that is not only letters, digits, - and _ goes in brackets and quotes, as in ${{request.query['page[size]']}}."
        )
    })
}

/// A path with names in brackets: `root.name['any text']["more"].name`.
fn quoted_path(text: &str) -> Option<Vec<String>> {
    let word = |text: &str| {
        let len = text.find(['.', '[']).unwrap_or(text.len());
        is_word(&text[..len]).then_some(len)
    };
    let len = word(text)?;
    let mut path = vec![text[..len].to_owned()];
    let mut rest = &text[len..];
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix('.') {
            let len = word(after)?;
            path.push(after[..len].to_owned());
            rest = &after[len..];
            continue;
        }
        let quoted = rest.strip_prefix('[')?;
        let quote = quoted.chars().next().filter(|c| matches!(c, '\'' | '"'))?;
        let (name, after) = quoted[1..].split_once(quote)?;
        // A plain name has one spelling, after a dot, so a workflow's text says what it reads.
        if name.is_empty() || is_word(name) {
            return None;
        }
        path.push(name.to_owned());
        rest = after.strip_prefix(']')?;
    }
    Some(path)
}

/// `path` as [`parse_path`] reads it, without the `${ }`.
pub fn path_text(path: &[String]) -> String {
    let mut out = String::new();
    for (at, name) in path.iter().enumerate() {
        if !is_word(name) {
            let quote = if name.contains('\'') { '"' } else { '\'' };
            out.extend(['[', quote]);
            out.push_str(name);
            out.extend([quote, ']']);
            continue;
        }
        if at > 0 {
            out.push('.');
        }
        out.push_str(name);
    }
    out
}

/// Splits a string into literal pieces and `${...}` paths (`$${` becomes literal `${`).
pub fn parse_template(text: &str) -> Result<Vec<TemplatePart>, String> {
    let mut out = Vec::new();
    // `text[last..]` is not split yet; `at` is where the next `$` is looked for.
    let (mut last, mut at) = (0, 0);
    while let Some(found) = text[at..].find('$') {
        let start = at + found;
        let tail = &text[start..];
        let (piece, end) = if tail.starts_with("$${") {
            (TemplatePart::Literal("${".to_owned()), start + 3)
        } else if tail.starts_with("${")
            && let Some(len) = tail.find('}')
        {
            (
                TemplatePart::Path(parse_path(&tail[2..len])?),
                start + len + 1,
            )
        } else {
            at = start + 1;
            continue;
        };
        if start > last {
            out.push(TemplatePart::Literal(text[last..start].to_owned()));
        }
        out.push(piece);
        (last, at) = (end, end);
    }
    if last < text.len() {
        out.push(TemplatePart::Literal(text[last..].to_owned()));
    }
    Ok(out)
}

/// Returns the path if `text` is a single placeholder with no surrounding text.
pub fn whole_placeholder(text: &str) -> Option<Vec<String>> {
    let pieces = parse_template(text).ok()?;
    if pieces.len() == 1
        && let Some(TemplatePart::Path(path)) = pieces.into_iter().next()
    {
        return Some(path);
    }
    None
}

/// Parses a workflow condition: `${a.b}`, `${a.b} > 100`, or such comparisons joined by `&&`,
/// `||`, `!` and parentheses (`&&` binds tighter than `||`).
pub fn parse_condition(text: &str) -> Result<ConditionExpr, String> {
    let mut parser = ConditionParser { text, at: 0 };
    let expr = parser.any()?;
    if parser.eat(")") {
        return Err(format!("\"{text}\" closes a \")\" that was never opened."));
    }
    Ok(expr)
}

struct ConditionParser<'t> {
    text: &'t str,
    at: usize,
}

impl<'t> ConditionParser<'t> {
    fn rest(&self) -> &'t str {
        self.text.get(self.at..).unwrap_or_default()
    }

    fn eat(&mut self, token: &str) -> bool {
        let rest = self.rest();
        let spaces = rest.len() - rest.trim_start().len();
        let found = rest.trim_start().starts_with(token);
        self.at += spaces + if found { token.len() } else { 0 };
        found
    }

    fn any(&mut self) -> Result<ConditionExpr, String> {
        let mut items = vec![self.all()?];
        while self.eat("||") {
            items.push(self.all()?);
        }
        Ok(joined(items, ConditionExpr::Any))
    }

    fn all(&mut self) -> Result<ConditionExpr, String> {
        let mut items = vec![self.unary()?];
        while self.eat("&&") {
            items.push(self.unary()?);
        }
        Ok(joined(items, ConditionExpr::All))
    }

    fn unary(&mut self) -> Result<ConditionExpr, String> {
        if self.eat("!") {
            return Ok(ConditionExpr::Not(Box::new(self.unary()?)));
        }
        if self.eat("(") {
            let inner = self.any()?;
            if !self.eat(")") {
                return Err(format!(
                    "\"{}\" opens a \"(\" that is never closed.",
                    self.text
                ));
            }
            return Ok(inner);
        }
        let rest = self.rest();
        let piece = rest.get(..comparison_end(rest)).unwrap_or_default();
        self.at += piece.len();
        let piece = piece.trim();
        if piece.is_empty() {
            let text = self.text;
            return Err(format!(
                "\"{text}\" is missing a comparison after &&, ||, ! or (."
            ));
        }
        Ok(ConditionExpr::Compare(
            piece.to_owned(),
            parse_comparison(piece)?,
        ))
    }
}

/// One item alone, or the items joined by `&&` or `||`.
fn joined(
    mut items: Vec<ConditionExpr>,
    join: fn(Vec<ConditionExpr>) -> ConditionExpr,
) -> ConditionExpr {
    if items.len() == 1
        && let Some(only) = items.pop()
    {
        return only;
    }
    join(items)
}

/// Where a comparison ends: at `&&`, `||` or `)` outside `${..}` and quotes.
fn comparison_end(rest: &str) -> usize {
    let mut closing: Option<char> = None;
    for (at, c) in rest.char_indices() {
        if let Some(close) = closing {
            if c == close {
                closing = None;
            }
            continue;
        }
        let tail = rest.get(at..).unwrap_or_default();
        if tail.starts_with("${") {
            closing = Some('}');
        } else if c == '\'' || c == '"' {
            closing = Some(c);
        } else if tail.starts_with("&&") || tail.starts_with("||") || c == ')' {
            return at;
        }
    }
    rest.len()
}

/// Parses one comparison (`${a.b}` or `${a.b} > 100`).
fn parse_comparison(text: &str) -> Result<Condition, String> {
    let Some((left_raw, compared)) = split_comparison(text) else {
        return Err(format!(
            "\"{text}\" is not a condition. Write ${{a.b}}, or ${{a.b}} followed by == != > >= < <= and a value; join conditions with && and ||, and turn one around with !."
        ));
    };
    let left = parse_path(left_raw)?;
    let (op, right) = match compared {
        Some((op, raw)) => (Some(op), Some(parse_condition_rhs(text, raw)?)),
        None => (None, None),
    };
    Ok(Condition { left, op, right })
}

/// An operator and the text of what it compares with.
type Compared<'t> = (ConditionOp, &'t str);

/// `${left}` alone, or followed by an operator and a value.
fn split_comparison(text: &str) -> Option<(&str, Option<Compared<'_>>)> {
    let (left, rest) = text.trim().strip_prefix("${")?.split_once('}')?;
    let rest = rest.trim_start();
    if rest.is_empty() {
        return Some((left, None));
    }
    let (op, raw) = ["==", "!=", ">=", "<=", ">", "<"]
        .into_iter()
        .find_map(|op| {
            let raw = rest.strip_prefix(op)?.trim_start();
            Some((ConditionOp::parse(op)?, raw))
        })?;
    (!raw.is_empty() && !raw.contains('\n')).then_some((left, Some((op, raw))))
}

fn parse_condition_rhs(full: &str, raw: &str) -> Result<ConditionRhs, String> {
    if raw.starts_with("${") && raw.ends_with('}') && !raw[2..raw.len() - 1].contains('}') {
        let inner = &raw[2..raw.len() - 1];
        return Ok(ConditionRhs::Path(parse_path(inner)?));
    }
    if let Some(unquoted) = strip_matching_quotes(raw) {
        return Ok(ConditionRhs::Value(Value::String(unquoted.to_owned())));
    }
    if NUMBER_LITERAL_RE.is_match(raw) {
        if let Ok(i) = raw.parse::<i64>() {
            return Ok(ConditionRhs::Value(Value::Number(Number::from(i))));
        }
        if let Ok(f) = raw.parse::<f64>()
            && let Some(num) = Number::from_f64(f)
        {
            return Ok(ConditionRhs::Value(Value::Number(num)));
        }
    }
    if raw == "true" {
        return Ok(ConditionRhs::Value(Value::Bool(true)));
    }
    if raw == "false" {
        return Ok(ConditionRhs::Value(Value::Bool(false)));
    }
    if raw == "null" {
        return Ok(ConditionRhs::Value(Value::Null));
    }
    if is_word(raw) {
        return Ok(ConditionRhs::Value(Value::String(raw.to_owned())));
    }
    Err(format!(
        "\"{full}\": \"{raw}\" is not a value. Use a number, true, false, null, a word or 'quoted text'."
    ))
}

fn strip_matching_quotes(raw: &str) -> Option<&str> {
    if raw.len() >= 2 {
        if raw.starts_with('\'') && raw.ends_with('\'') && !raw[1..raw.len() - 1].contains('\'') {
            return Some(&raw[1..raw.len() - 1]);
        }
        if raw.starts_with('"') && raw.ends_with('"') && !raw[1..raw.len() - 1].contains('"') {
            return Some(&raw[1..raw.len() - 1]);
        }
    }
    None
}

/// The scope root holding the caller's principal (null when the caller is anonymous).
const AUTH_ROOT: &str = "auth";

/// The scope root of `onError` and `undo` entries, holding the error that started them.
const ERROR_ROOT: &str = "error";

/// The scope root holding what the caller sent, of which any part may be left out.
const REQUEST_ROOT: &str = "request";

/// Reads a path from `scope`, returning `Lookup::Absent` if a trailing object key does not exist.
/// In the request, an object left out reads like its field left out: `${request.body.options.key}`
/// is absent with and without `options` (BLOK-286). So do the caller's optional parts (BLOK-372)
/// and what an error may not carry: `${error.details.status}` of one with no details (BLOK-379).
pub fn read_path(path: &[String], scope: &Scope, workflow_id: &str) -> Result<Lookup, BlokError> {
    let left_out = path
        .first()
        .is_some_and(|root| [REQUEST_ROOT, AUTH_ROOT, ERROR_ROOT].contains(&root.as_str()));
    read_path_in(path, scope, workflow_id, left_out)
}

/// `read_path` for a condition: a path that reaches nothing on the way (a key that is not there,
/// an item past a list's end, a null) is `Lookup::Absent`, which compares equal to null, so
/// `${order.items.0.sku} != null` asks whether there is one.
fn read_condition_path(
    path: &[String],
    scope: &Scope,
    workflow_id: &str,
) -> Result<Lookup, BlokError> {
    read_path_in(path, scope, workflow_id, true)
}

fn read_path_in(
    path: &[String],
    scope: &Scope,
    workflow_id: &str,
    nothing_is_absent: bool,
) -> Result<Lookup, BlokError> {
    let Some((root, rest)) = path.split_first() else {
        return Err(BlokError::workflow_ref(
            "Empty reference path.",
            workflow_id,
        ));
    };
    let Some(mut current) = scope.get_root(root) else {
        if scope
            .entries
            .get(root.as_str())
            .is_some_and(Option::is_none)
        {
            return Ok(Lookup::Absent);
        }
        return Err(BlokError::workflow_ref(
            format!(
                "\"${{{}}}\" is not available at this point.",
                path_text(path)
            ),
            workflow_id,
        ));
    };
    for (idx, field) in rest.iter().enumerate() {
        let next = match current {
            Value::Object(map) => map.get(field),
            Value::Array(list) => {
                if let Ok(index) = field.parse::<usize>() {
                    list.get(index)
                } else {
                    return Ok(Lookup::Absent);
                }
            }
            // An anonymous caller's `${auth}` is null; every field of it reads as null too.
            Value::Null if root == AUTH_ROOT => return Ok(Lookup::Present(Value::Null)),
            Value::Null if nothing_is_absent => return Ok(Lookup::Absent),
            _ => {
                return Err(BlokError::workflow_ref(
                    format!("\"${{{}}}\" has nothing at \"{field}\".", path_text(path)),
                    workflow_id,
                ));
            }
        };
        if let Some(found) = next {
            current = found;
        } else if nothing_is_absent {
            return Ok(Lookup::Absent);
        } else {
            return missing_or_absent(path, rest, idx, workflow_id);
        }
    }
    Ok(Lookup::Present(current.clone()))
}

fn missing_or_absent(
    path: &[String],
    rest: &[String],
    idx: usize,
    workflow_id: &str,
) -> Result<Lookup, BlokError> {
    if idx + 1 == rest.len() {
        return Ok(Lookup::Absent);
    }
    let next_field = &rest[idx + 1];
    Err(BlokError::workflow_ref(
        format!(
            "\"${{{}}}\" has nothing at \"{next_field}\".",
            path_text(path)
        ),
        workflow_id,
    ))
}

/// Renders a template string against `scope`, preserving the underlying JSON type for whole placeholders.
pub fn render_string(text: &str, scope: &Scope, workflow_id: &str) -> Result<Lookup, BlokError> {
    let pieces = parse_template(text).map_err(|msg| BlokError::workflow_ref(msg, workflow_id))?;
    if pieces.len() == 1
        && let TemplatePart::Path(path) = &pieces[0]
    {
        return read_path(path, scope, workflow_id);
    }
    let mut out = String::new();
    for piece in pieces {
        match piece {
            TemplatePart::Literal(lit) => out.push_str(&lit),
            // What tells of a failure must not fail over a part the error does not have.
            TemplatePart::Path(path) if path.first().is_some_and(|root| root == ERROR_ROOT) => {
                if let Lookup::Present(val) = read_path(&path, scope, workflow_id)? {
                    out.push_str(&format_json_value(&val).unwrap_or_default());
                }
            }
            TemplatePart::Path(path) => match read_path(&path, scope, workflow_id)? {
                Lookup::Absent => {
                    return Err(BlokError::workflow_ref(
                        format!("\"{text}\" has an empty placeholder."),
                        workflow_id,
                    ));
                }
                Lookup::Present(val) => {
                    let Some(formatted) = format_json_value(&val) else {
                        return Err(BlokError::workflow_ref(
                            format!("\"{text}\" has an empty placeholder."),
                            workflow_id,
                        ));
                    };
                    out.push_str(&formatted);
                }
            },
        }
    }
    Ok(Lookup::Present(Value::String(out)))
}

/// Recursively renders JSON step inputs or workflow result templates.
/// Object keys whose placeholder evaluates to `Lookup::Absent` are omitted so defaults apply.
pub fn render_json(value: &Value, scope: &Scope, workflow_id: &str) -> Result<Lookup, BlokError> {
    match value {
        Value::String(text) => render_string(text, scope, workflow_id),
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                match render_json(item, scope, workflow_id)? {
                    Lookup::Present(val) => out.push(val),
                    Lookup::Absent => out.push(Value::Null),
                }
            }
            Ok(Lookup::Present(Value::Array(out)))
        }
        Value::Object(map) => {
            let mut out = Map::new();
            for (key, entry) in map {
                if let Lookup::Present(val) = render_json(entry, scope, workflow_id)? {
                    out.insert(key.clone(), val);
                }
            }
            Ok(Lookup::Present(Value::Object(out)))
        }
        other => Ok(Lookup::Present(other.clone())),
    }
}

/// `render_json` for the `result` of a route with `response.absentAsNull`: a key whose placeholder
/// reads nothing is null instead of left out (BLOK-283).
pub fn render_with_nulls(
    value: &Value,
    scope: &Scope,
    workflow_id: &str,
) -> Result<Lookup, BlokError> {
    match value {
        Value::Object(map) => {
            let mut out = Map::new();
            for (key, entry) in map {
                let val = match render_with_nulls(entry, scope, workflow_id)? {
                    Lookup::Present(val) => val,
                    Lookup::Absent => Value::Null,
                };
                out.insert(key.clone(), val);
            }
            Ok(Lookup::Present(Value::Object(out)))
        }
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                match render_with_nulls(item, scope, workflow_id)? {
                    Lookup::Present(val) => out.push(val),
                    Lookup::Absent => out.push(Value::Null),
                }
            }
            Ok(Lookup::Present(Value::Array(out)))
        }
        other => render_json(other, scope, workflow_id),
    }
}

/// Evaluates a condition string against `scope` following `PATTERN.md` rules.
pub fn eval_condition(text: &str, scope: &Scope, workflow_id: &str) -> Result<bool, BlokError> {
    let parsed = parse_condition(text).map_err(|msg| BlokError::workflow_if(msg, workflow_id))?;
    eval_expr(&parsed, scope, workflow_id)
}

/// `&&` and `||` stop at the first comparison that decides, so a later one may read a field the
/// earlier one proved is there.
fn eval_expr(expr: &ConditionExpr, scope: &Scope, workflow_id: &str) -> Result<bool, BlokError> {
    match expr {
        ConditionExpr::Compare(text, comparison) => {
            eval_comparison(text, comparison, scope, workflow_id)
        }
        ConditionExpr::Not(inner) => Ok(!eval_expr(inner, scope, workflow_id)?),
        ConditionExpr::All(items) => {
            for item in items {
                if !eval_expr(item, scope, workflow_id)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        ConditionExpr::Any(items) => {
            for item in items {
                if eval_expr(item, scope, workflow_id)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
    }
}

fn eval_comparison(
    text: &str,
    parsed: &Condition,
    scope: &Scope,
    workflow_id: &str,
) -> Result<bool, BlokError> {
    let lhs = read_condition_path(&parsed.left, scope, workflow_id)?;
    let (Some(op), Some(rhs_spec)) = (parsed.op, parsed.right.as_ref()) else {
        return match lhs {
            Lookup::Present(Value::Bool(flag)) => Ok(flag),
            _ => Err(BlokError::workflow_if(
                format!("\"{text}\" is not true or false."),
                workflow_id,
            )),
        };
    };
    let rhs = match rhs_spec {
        ConditionRhs::Path(path) => read_condition_path(path, scope, workflow_id)?,
        ConditionRhs::Value(val) => Lookup::Present(val.clone()),
    };
    match op {
        ConditionOp::Eq => Ok(lookup_eq(&lhs, &rhs)),
        ConditionOp::Ne => Ok(!lookup_eq(&lhs, &rhs)),
        ConditionOp::Gt | ConditionOp::Gte | ConditionOp::Lt | ConditionOp::Lte => {
            let (Some(a), Some(b)) = (lookup_as_f64(&lhs), lookup_as_f64(&rhs)) else {
                return Err(BlokError::workflow_if(
                    format!("\"{text}\" compares things that are not numbers."),
                    workflow_id,
                ));
            };
            Ok(match op {
                ConditionOp::Gt => a > b,
                ConditionOp::Gte => a >= b,
                ConditionOp::Lt => a < b,
                _ => a <= b,
            })
        }
    }
}

/// Strict equality where a path that reads nothing equals null (`${x.list.0} == null` on an
/// empty list), as the docs' `${request.body.note} == null` guard expects.
fn lookup_eq(a: &Lookup, b: &Lookup) -> bool {
    match (a, b) {
        (Lookup::Absent, Lookup::Absent | Lookup::Present(Value::Null))
        | (Lookup::Present(Value::Null), Lookup::Absent) => true,
        (Lookup::Present(va), Lookup::Present(vb)) => json_strict_eq(va, vb),
        _ => false,
    }
}

fn lookup_as_f64(val: &Lookup) -> Option<f64> {
    match val {
        Lookup::Present(Value::Number(num)) => num.as_f64(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {

    use serde_json::json;

    use super::*;

    /// The grammar as the regexes the parsers replaced, which say it in one line each.
    struct Grammar {
        token: Regex,
        path: Regex,
        name: Regex,
        quoted_word: Regex,
        comparison: Regex,
    }

    impl Grammar {
        fn new() -> Self {
            let of = |text| Regex::new(text).unwrap();
            Self {
                token: of(r"\$\$\{|\$\{([^}]*)\}"),
                path: of(r#"^[A-Za-z0-9_-]+(\.[A-Za-z0-9_-]+|\['[^']+'\]|\["[^"]+"\])*$"#),
                name: of(r#"\['([^']+)'\]|\["([^"]+)"\]|([A-Za-z0-9_-]+)"#),
                quoted_word: of(r#"\['[A-Za-z0-9_-]+'\]|\["[A-Za-z0-9_-]+"\]"#),
                comparison: of(r"^\s*\$\{([^}]*)\}\s*(?:(==|!=|>=|<=|>|<)\s*(.+?))?\s*$"),
            }
        }

        fn path(&self, inside: &str) -> Option<Vec<String>> {
            let inside = inside.trim();
            let name = |caps: regex::Captures<'_>| {
                let part = caps.iter().skip(1).flatten().next();
                part.map_or_else(String::new, |part| part.as_str().to_owned())
            };
            let quoted_word = self.quoted_word.is_match(inside);
            (self.path.is_match(inside) && !quoted_word)
                .then(|| self.name.captures_iter(inside).map(name).collect())
        }

        fn template(&self, text: &str) -> Option<Vec<TemplatePart>> {
            let literal = |text: &str| TemplatePart::Literal(text.to_owned());
            let (mut out, mut last) = (Vec::new(), 0);
            for caps in self.token.captures_iter(text) {
                let whole = caps.get(0)?;
                if whole.start() > last {
                    out.push(literal(&text[last..whole.start()]));
                }
                out.push(match caps.get(1) {
                    Some(inner) => TemplatePart::Path(self.path(inner.as_str())?),
                    None => literal("${"),
                });
                last = whole.end();
            }
            if last < text.len() {
                out.push(literal(&text[last..]));
            }
            Some(out)
        }

        fn comparison(&self, text: &str) -> Option<Condition> {
            let caps = self.comparison.captures(text)?;
            let left = self.path(&caps[1])?;
            let (op, right) = match (caps.get(2), caps.get(3)) {
                (Some(op), Some(raw)) => (
                    ConditionOp::parse(op.as_str()),
                    Some(parse_condition_rhs(text, raw.as_str()).ok()?),
                ),
                _ => (None, None),
            };
            Some(Condition { left, op, right })
        }
    }

    /// Every string of up to `len` of `pieces`.
    fn every(pieces: &[&str], len: usize) -> Vec<String> {
        let mut all = vec![String::new()];
        let mut from = 0;
        for _ in 0..len {
            let to = all.len();
            for at in from..to {
                for piece in pieces {
                    all.push(format!("{}{piece}", all[at]));
                }
            }
            from = to;
        }
        all
    }

    #[test]
    fn templates_and_comparisons_parse_as_their_grammar_says() {
        let grammar = Grammar::new();
        for text in every(&["$", "{", "}", "a", ".", " ", "é", "${a.b}"], 5) {
            assert_eq!(
                parse_template(&text).ok(),
                grammar.template(&text),
                "{text:?}"
            );
        }
        for inside in every(&["a", ".", "[", "]", "'", "\"", " "], 6) {
            let text = format!("${{{inside}}}");
            let read = parse_template(&text).ok();
            assert_eq!(read, grammar.template(&text), "{text:?}");
            // What a path is shown as reads back as the same path.
            if let Some([TemplatePart::Path(path)]) = read.as_deref()
                && !path
                    .iter()
                    .any(|name| name.contains('\'') && name.contains('"'))
            {
                assert_eq!(parse_path(&path_text(path)).as_ref(), Ok(path), "{text:?}");
            }
        }
        let pieces = [
            "${a}", "${a.b}", "=", "!", ">", "<", " ", "7", "'x y'", "\n",
        ];
        for text in every(&pieces, 5) {
            assert_eq!(
                parse_comparison(&text).ok(),
                grammar.comparison(&text),
                "{text:?}"
            );
        }
    }

    #[test]
    fn a_scope_shares_its_values_instead_of_copying_them() {
        let page = serde_json::json!({ "rows": [1, 2, 3] });
        let held = |scope: &Scope, key: &str| scope.get_root(key).map(std::ptr::from_ref);
        let mut scope = Scope::new();
        scope.set("out", page.clone());
        scope.alias("prev", "out");
        assert_eq!(held(&scope, "prev"), held(&scope, "out"));

        let mut branch = scope.child();
        assert_eq!(held(&branch, "out"), held(&scope, "out"));
        branch.set("side", serde_json::json!("b"));
        let side = held(&branch, "side");
        branch.skip("skipped");
        branch.set("prev", serde_json::json!("side"));
        scope.adopt_new(branch);
        assert_eq!(held(&scope, "side"), side);
        assert_eq!(held(&scope, "prev"), held(&scope, "out"));
        assert_eq!(scope.entries.get("skipped"), Some(&None));

        // Still held by another scope (an undo's): the value comes out as a copy, unchanged.
        let undo = scope.child();
        assert_eq!(scope.into_root("prev"), Some(page.clone()));
        assert_eq!(undo.into_root("out"), Some(page));
    }

    /// BLOK-379: a failure is told whatever its error carries.
    #[test]
    fn a_part_an_error_does_not_have_is_left_out() {
        for details in [Value::Null, serde_json::json!({ "body": "x" })] {
            let mut scope = Scope::new();
            scope.set(
                "error",
                serde_json::json!({ "code": "http_lost", "details": details }),
            );
            let inputs = serde_json::json!({
                "status": "${error.details.status}",
                "first": "${error.details.errors.0.message}",
                "text": "${error.code} (${error.details.status})",
            });
            let read = render_json(&inputs, &scope, "wf").unwrap();
            let want = serde_json::json!({ "text": "http_lost ()" });
            assert!(matches!(read, Lookup::Present(got) if got == want));
        }
    }

    #[test]
    fn an_anonymous_auth_reads_as_null_at_every_depth() {
        let mut scope = Scope::new();
        scope.set("auth", Value::Null);
        scope.set("order", Value::Null);
        let path = |text: &str| parse_path(text).unwrap_or_default();
        for text in ["auth", "auth.subject", "auth.claims.plan"] {
            let read = read_path(&path(text), &scope, "wf").ok();
            assert!(matches!(read, Some(Lookup::Present(Value::Null))), "{text}");
        }
        // Only `auth`: a field of another null value is still a wrong reference.
        assert!(read_path(&path("order.id"), &scope, "wf").is_err());
    }

    #[test]
    fn a_key_that_reads_nothing_is_left_out_or_null_as_asked() {
        let mut scope = Scope::new();
        scope.set("made", json!({ "rows": [], "note": null }));
        scope.skip("later");
        let result = json!({ "token": "${made.rows.0}", "in": { "a": "${made.rows.1}" },
            "gone": "${made.name}", "later": "${later.rows.0}", "all": "${made.rows}" });
        let want =
            json!({ "token": null, "in": { "a": null }, "gone": null, "later": null, "all": [] });
        let got = render_with_nulls(&result, &scope, "wf");
        assert_eq!(got.unwrap(), Lookup::Present(want));
        // A step's input still leaves it out, so the node's default applies.
        let input = render_json(&result, &scope, "wf");
        assert_eq!(
            input.unwrap(),
            Lookup::Present(json!({ "in": {}, "all": [] }))
        );
    }

    #[test]
    fn an_object_the_caller_left_out_is_absent_like_its_field() {
        let mut scope = Scope::new();
        let path = parse_path("request.body.options.key").unwrap_or_default();
        for body in [
            json!({}),
            json!({ "options": null }),
            json!({ "options": {} }),
        ] {
            scope.set("request", json!({ "body": body }));
            let read = read_path(&path, &scope, "wf").ok();
            assert!(matches!(read, Some(Lookup::Absent)), "{body}");
        }
        // A text where an object is read is still a wrong reference, and so is a step's field.
        scope.set("request", json!({ "body": { "options": "x" } }));
        assert!(read_path(&path, &scope, "wf").is_err());
        scope.set("order", json!({}));
        let step = parse_path("order.options.key").unwrap_or_default();
        assert!(read_path(&step, &scope, "wf").is_err());
    }

    #[test]
    fn a_condition_joins_comparisons_and_names_the_one_it_cannot_read() {
        let parsed = parse_condition("${a} == 'x && (y)' || !(${b} > 1 && ${c})");
        let texts: Vec<&str> = parsed
            .iter()
            .flat_map(|p| p.comparisons())
            .map(|(t, _)| t)
            .collect();
        assert_eq!(texts, ["${a} == 'x && (y)'", "${b} > 1", "${c}"]);
        for (text, error) in [
            ("(${a}", "opens a \"(\" that is never closed"),
            ("${a})", "closes a \")\" that was never opened"),
            ("${a} &&", "is missing a comparison after &&"),
            ("${a} && ${b} = 1", "\"${b} = 1\" is not a condition"),
        ] {
            let message = parse_condition(text).err().unwrap_or_default();
            assert!(message.contains(error), "{text}: {message}");
        }
    }

    // BLOK-143: a path that reads nothing (an empty list's first item, a key that is not
    // there, a field under either) compares equal to null in a condition, as a value set to null
    // does; a field of a value that is not an object or a list is still a wrong reference.
    #[test]
    fn a_condition_reads_a_missing_path_as_null() {
        let mut scope = Scope::new();
        scope.set(
            "x",
            serde_json::json!({ "list": [], "name": "a", "none": null }),
        );
        scope.set("y", serde_json::json!({ "list": [{ "field": 1 }] }));
        let holds = |text: &str| eval_condition(text, &scope, "wf").ok();
        for (text, want) in [
            ("${x.list.0} != null", false),
            ("${x.list.0} == null", true),
            ("${x.list.0.field} == null", true),
            ("${x.list.0.field} != null", false),
            ("${x.gone} == null", true),
            ("${x.gone.deeper} == null", true),
            ("${x.none.deeper} == null", true),
            ("${x.none} == null", true),
            ("${x.gone} == ${x.none}", true),
            ("${x.gone} == 'a'", false),
            ("${y.list.0} != null", true),
            ("${y.list.0.field} == 1", true),
            ("${y.list.0.field} == null", false),
        ] {
            assert_eq!(holds(text), Some(want), "{text}");
        }
        assert!(eval_condition("${x.name.field} == null", &scope, "wf").is_err());
        assert!(eval_condition("${nowhere} == null", &scope, "wf").is_err());
    }

    /// BLOK-305: a query of Trigger.dev's API.
    #[test]
    fn a_name_with_other_characters_is_read_in_brackets() {
        let mut scope = Scope::new();
        scope.set(
            "request",
            json!({ "query": { "page[size]": "7", "filter[it's]": "x" }, "body": { "a b": [{ "c.d": 1 }] } }),
        );
        let read = |text: &str| match render_json(&json!(text), &scope, "wf") {
            Ok(Lookup::Present(value)) => Some(value),
            _ => None,
        };
        assert_eq!(read("${request.query['page[size]']}"), Some(json!("7")));
        assert_eq!(
            read("n=${request.query[\"filter[it's]\"]}"),
            Some(json!("n=x"))
        );
        assert_eq!(read("${request.body['a b'].0['c.d']}"), Some(json!(1)));
        let holds = |text: &str| eval_condition(text, &scope, "wf").ok();
        assert_eq!(
            holds("${request.query['page[size]']} == '7' && ${request.query['a == b']} == null"),
            Some(true)
        );
        assert_eq!(
            path_text(&["a".into(), "it's".into(), "b".into()]),
            "a[\"it's\"].b"
        );
        let refused = parse_path("request.query[page]").unwrap_err();
        assert!(refused.contains("brackets and quotes"), "{refused}");
        assert!(parse_path("request['query']").is_err());
    }
}
