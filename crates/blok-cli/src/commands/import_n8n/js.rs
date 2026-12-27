//! n8n's expressions as JavaScript the generated steps run. `={{ $json.name }}` is `$json.name`,
//! and a text around it becomes a template literal; the methods n8n adds to a value go through
//! `ext`. What a step cannot read here is kept in `pending`, for the report.
use std::collections::BTreeSet;
use std::fmt::Write as _;

use blok_lower::script::{self, Script};
use serde_json::Value;

/// What the steps' scope has (`scope` in files/items.mjs).
const SCOPE: &[&str] = &[
    "$json",
    "$binary",
    "$data",
    "$input",
    "$",
    "$node",
    "$items",
    "$item",
    "$jmespath",
    "$jmesPath",
    "items",
    "item",
    "$itemIndex",
    "$position",
    "$runIndex",
    "$workflow",
    "$execution",
    "$prevNode",
    "$env",
    "$vars",
    "$if",
    "$ifEmpty",
    "$max",
    "$min",
    "numberList",
    "$getWorkflowStaticData",
    "$now",
    "$today",
    "$helpers",
    "$fromAI",
    "$fromAi",
    "$fromai",
    "$pageCount",
    "$request",
    "$response",
];
const DATES: &[&str] = &["DateTime", "Duration", "Interval"];
/// n8n's own methods, which a value here does not have.
const METHODS: &[&str] = &[
    "isEmpty",
    "isNotEmpty",
    "toJsonString",
    "base64Encode",
    "base64Decode",
    "extractDomain",
    "extractEmail",
    "extractUrl",
    "extractUrlPath",
    "hash",
    "isDomain",
    "isEmail",
    "isNumeric",
    "isUrl",
    "parseJson",
    "quote",
    "removeTags",
    "removeMarkdown",
    "replaceSpecialChars",
    "toBoolean",
    "toNumber",
    "toInt",
    "toFloat",
    "toSentenceCase",
    "toSnakeCase",
    "toTitleCase",
    "toDateTime",
    "urlEncode",
    "urlDecode",
    "abs",
    "ceil",
    "floor",
    "round",
    "format",
    "isEven",
    "isOdd",
    "append",
    "average",
    "chunk",
    "compact",
    "difference",
    "first",
    "intersection",
    "last",
    "max",
    "min",
    "mergeIntoObject",
    "merge",
    "pluck",
    "randomItem",
    "removeDuplicates",
    "unique",
    "renameKeys",
    "smartJoin",
    "sum",
    "union",
    "hasField",
    "removeField",
    "removeFieldsContaining",
    "keepFieldsContaining",
    "plus",
    "minus",
    "diffTo",
    "diffToNow",
    "extract",
    "isBetween",
    "isInteger",
    "beginningOf",
    "endOfMonth",
    "isWeekend",
    "isInLast",
    "toDate",
    "keys",
    "values",
];
const OWN_METHODS_OF: &[&str] = &[
    "Math", "Number", "Object", "JSON", "Date", "Array", "String",
];
const ON_DATES: &[&str] = &["toDateTime", "diffTo", "diffToNow"];

/// What the links that go on with a run start with.
pub(super) const APP_URL: &str = "BLOK_PUBLIC_APP_URL";

/// JavaScript that has been written for one step, and what it needs.
#[derive(Debug, Default, Clone)]
pub(super) struct Js {
    /// Names it takes from the scope.
    pub scope: BTreeSet<String>,
    /// Names it imports from the shared files.
    pub helpers: BTreeSet<String>,
    pub dates: BTreeSet<String>,
    pub uses_dates: bool,
    pub steps: BTreeSet<String>,
    /// Environment variables: `$env.NAME` and `$vars.NAME`.
    pub env: BTreeSet<String>,
    pub keeps_state: bool,
    pub calls_out: bool,
    pub pending: BTreeSet<String>,
    /// The texts of code that names a step by a value only known when it runs.
    some_step: Option<BTreeSet<String>>,
}

impl Js {
    /// Whether it searches with a JMESPath query.
    pub(super) fn searches(&self) -> bool {
        self.scope.contains("$jmespath") || self.scope.contains("$jmesPath")
    }

    /// The JavaScript of a parameter.
    pub(super) fn value(&mut self, value: &Value) -> String {
        match value {
            Value::String(s) => match s.strip_prefix('=') {
                Some(expression) => self.text(expression),
                None => literal(s),
            },
            Value::Array(list) => {
                let parts: Vec<String> = list.iter().map(|v| self.value(v)).collect();
                wrap("[", &parts, "]")
            }
            Value::Object(map) => {
                let parts: Vec<String> = map
                    .iter()
                    .map(|(k, v)| format!("{}: {}", key(k), self.value(v)))
                    .collect();
                wrap("{ ", &parts, " }")
            }
            other => other.to_string(),
        }
    }

    /// A text with `{{ }}` parts, or the value itself when it is one part alone.
    fn text(&mut self, source: &str) -> String {
        let parts = split(source);
        if let [Part::Code(code)] = parts.as_slice() {
            return self.code(code, false);
        }
        if let [Part::Text(only)] = parts.as_slice() {
            return literal(only);
        }
        let mut out = String::from("`");
        for part in &parts {
            match part {
                Part::Text(text) => out.push_str(&in_template(text)),
                Part::Code(code) => {
                    let code = self.code(code, true);
                    let _ = write!(out, "${{{code}}}");
                }
            }
        }
        out.push('`');
        out
    }

    /// One expression; `in_text` when it goes inside a text.
    fn code(&mut self, source: &str, in_text: bool) -> String {
        let source = source.trim().trim_end_matches(';').trim_end();
        if source.is_empty() {
            return if in_text { "\"\"" } else { "undefined" }.to_owned();
        }
        let read = match script::expression(source) {
            Ok(read) => read,
            Err(why) => {
                let short: String = source.chars().take(120).collect();
                self.pending
                    .insert(format!("the expression {{{{ {short} }}}} ({why})"));
                return literal(source);
            }
        };
        let made = self.adapt(source, &read);
        self.note(&read, &made);
        let made = tidy(&made);
        if in_text {
            self.helpers.insert("text".to_owned());
            return if is_plain(&made) {
                format!("text({made})")
            } else {
                format!("text(() => {})", as_body(&made))
            };
        }
        if is_plain(&made) {
            return made;
        }
        self.helpers.insert("read".to_owned());
        format!("read(() => {})", as_body(&made))
    }

    /// Sends the methods n8n adds to a value through `ext`.
    fn adapt(&mut self, source: &str, read: &Script) -> String {
        let mut edits: Vec<(usize, usize, String)> = Vec::new();
        for m in &read.methods {
            let own = m.on.as_deref().is_some_and(|on| {
                OWN_METHODS_OF.contains(&on) || DATES.contains(&on) || on == "$input"
            });
            let object = source.get(m.object.0..m.object.1).unwrap_or_default();
            let of_step = matches!(m.name.as_str(), "first" | "last")
                && (object.starts_with("$(") || object.starts_with("$input"))
                && object.ends_with(')')
                && !object.contains(".all(");
            if own || of_step || !METHODS.contains(&m.name.as_str()) {
                continue;
            }
            let Some(paren) = source.get(m.args..).and_then(|rest| rest.find('(')) else {
                continue;
            };
            self.helpers.insert("ext".to_owned());
            if ON_DATES.contains(&m.name.as_str()) || matches!(m.name.as_str(), "format") {
                self.uses_dates = true;
            }
            edits.push((m.object.0, m.object.0, "ext(".to_owned()));
            let comma = if m.has_args { ", " } else { "" };
            let named = format!(", \"{}\"{comma}", m.name);
            edits.push((m.object.1, m.args + paren + 1, named));
        }
        edits.sort_by_key(|e| (e.0, e.1));
        replace(source, &edits)
    }

    /// Keeps what a piece of code reads.
    fn note(&mut self, read: &Script, made: &str) {
        for name in read.reads.difference(&read.declares) {
            if SCOPE.contains(&name.as_str()) {
                self.scope.insert(name.clone());
            } else if DATES.contains(&name.as_str()) {
                self.dates.insert(name.clone());
                self.uses_dates = true;
            } else if name.starts_with('$') {
                self.pending
                    .insert(format!("{name}, which BLOK does not have"));
            } else if name == "fetch" {
                self.calls_out = true;
            }
        }
        if made.contains("$now") || made.contains("$today") {
            self.uses_dates = true;
        }
        self.steps.extend(read.steps.iter().cloned());
        if read.any_step {
            let texts = self.some_step.get_or_insert_default();
            texts.extend(read.texts.iter().cloned());
        }
        for (object, field) in &read.fields {
            if object == "$env" || object == "$vars" {
                self.env.insert(field.clone());
            } else if object == "$execution" && field.starts_with("resume") {
                self.env.insert(APP_URL.to_owned());
            }
        }
        if read.reads.contains("$getWorkflowStaticData") {
            self.keeps_state = true;
        }
    }

    /// The body of a Code node, as it is.
    pub(super) fn body(&mut self, source: &str) -> String {
        match script::function_body(source) {
            Ok(read) => {
                self.note(&read, source);
                self.outside(source, &read);
            }
            Err(why) => {
                self.pending.insert(format!(
                    "its code, which is not JavaScript that can be read ({why})"
                ));
                return "return [];".to_owned();
            }
        }
        // What n8n puts on `this` comes with the other names a step reads.
        source.trim_end().replace("this.helpers", "$helpers")
    }

    /// Code that names a step by a value gets every step whose name it has as a text, and when it
    /// has none, every step before it.
    pub(super) fn find_steps(&mut self, is_step: impl Fn(&str) -> bool, before: &[String]) {
        let Some(texts) = self.some_step.take() else {
            return;
        };
        let written: Vec<String> = texts.into_iter().filter(|t| is_step(t)).collect();
        if written.is_empty() {
            self.steps.extend(before.iter().cloned());
        }
        self.steps.extend(written);
    }

    /// What n8n gives to code and a handler does not have.
    fn outside(&mut self, source: &str, read: &Script) {
        let helped = source.contains("this.helpers") || read.reads.contains("$helpers");
        if helped {
            self.scope.insert("$helpers".to_owned());
            let calls = source.split("helpers.").skip(1).map(word);
            for name in calls.filter(|name| !name.is_empty()) {
                match name {
                    "prepareBinaryData" | "getBinaryDataBuffer" => {}
                    "httpRequest" => self.calls_out = true,
                    _ => {
                        self.pending.insert(format!(
                            "this.helpers.{name}, a call of n8n's own: an http/request@1 step or fetch does the same"
                        ));
                    }
                }
            }
        }
        if read.reads.contains("require") && !read.declares.contains("require") {
            self.helpers.insert("require".to_owned());
        }
        if source.contains("await import(") || read.reads.contains("import") {
            self.pending
                .insert("a package it imports: list it in the contract's uses.packages".to_owned());
        }
    }

    /// JavaScript of ours, whose names are looked for like a person's.
    pub(super) fn ours(&mut self, source: &str, helpers: &[&str]) {
        let Ok(read) = script::expression(source) else {
            return;
        };
        for name in read.reads.difference(&read.declares) {
            if helpers.contains(&name.as_str()) {
                self.helpers.insert(name.clone());
            } else if SCOPE.contains(&name.as_str()) {
                self.scope.insert(name.clone());
            }
        }
    }
}

/// The name a text starts with.
fn word(text: &str) -> &str {
    let end = text.find(|c: char| !c.is_ascii_alphanumeric());
    &text[..end.unwrap_or(text.len())]
}

pub(super) enum Part {
    Text(String),
    Code(String),
}

/// Splits a text in its `{{ }}` parts. A part ends at the first `}}` that leaves one expression.
pub(super) fn split(source: &str) -> Vec<Part> {
    let mut parts = Vec::new();
    let mut rest = source;
    while let Some(open) = rest.find("{{") {
        let (before, inside) = (&rest[..open], &rest[open + 2..]);
        let Some(end) = closing(inside) else { break };
        if !before.is_empty() {
            parts.push(Part::Text(before.to_owned()));
        }
        parts.push(Part::Code(inside[..end].to_owned()));
        rest = &inside[end + 2..];
    }
    if !rest.is_empty() || parts.is_empty() {
        parts.push(Part::Text(rest.to_owned()));
    }
    parts
}

fn closing(inside: &str) -> Option<usize> {
    let ends: Vec<usize> = inside.match_indices("}}").map(|(at, _)| at).collect();
    let reads = |at: &&usize| {
        let code = inside[..**at].trim().trim_end_matches(';');
        code.is_empty() || script::expression(code).is_ok()
    };
    // `}}}` ends an object literal and then the part.
    let shifted = ends.iter().map(|at| at + 1);
    let all: BTreeSet<usize> = ends
        .iter()
        .copied()
        .chain(shifted.filter(|at| inside[*at..].starts_with("}}")))
        .collect();
    all.iter().take(40).find(reads).or(ends.first()).copied()
}

fn replace(source: &str, edits: &[(usize, usize, String)]) -> String {
    let mut out = String::new();
    let mut at = 0;
    for (from, to, with) in edits {
        out.push_str(source.get(at..*from).unwrap_or_default());
        out.push_str(with);
        at = (*to).max(at);
    }
    out.push_str(source.get(at..).unwrap_or_default());
    out
}

/// Reads at most one field off a name, so nothing in it can fail.
fn is_plain(code: &str) -> bool {
    let word = |s: &str| {
        !s.is_empty()
            && !s.starts_with(|c: char| c.is_ascii_digit())
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
    };
    let number = code.parse::<f64>().is_ok();
    match code.split_once('.') {
        _ if number => true,
        Some((name, field)) => name == "$json" && word(field),
        None => word(code),
    }
}

/// An arrow function's body: an object needs parentheses around it, and so does a comment's end.
fn as_body(code: &str) -> String {
    let comment = code.lines().last().is_some_and(|l| l.contains("//"));
    if comment {
        format!("({code}\n)")
    } else if code.starts_with('{') {
        format!("({code})")
    } else {
        code.to_owned()
    }
}

fn tidy(code: &str) -> String {
    code.trim().to_owned()
}

fn in_template(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('`', "\\`")
        .replace("${", "\\${")
}

/// A text as a JavaScript literal; one with many lines keeps them.
pub(super) fn literal(text: &str) -> String {
    if text.contains('\n') && !text.contains('\r') {
        return format!("`{}`", in_template(text));
    }
    Value::String(text.to_owned()).to_string()
}

/// An object's key, quoted only when it must be.
pub(super) fn key(name: &str) -> String {
    let word = !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
        && name != "__proto__";
    if word {
        name.to_owned()
    } else {
        Value::String(name.to_owned()).to_string()
    }
}

/// `open a, b close`, in one line when it fits.
pub(super) fn wrap(open: &str, parts: &[String], close: &str) -> String {
    let one = parts.join(", ");
    if parts.is_empty() {
        return format!("{}{}", open.trim(), close.trim());
    }
    if one.len() < 90 && !one.contains('\n') {
        return format!("{open}{one}{close}");
    }
    let mut out = format!("{}\n", open.trim());
    for part in parts {
        let _ = writeln!(out, "  {},", indent(part));
    }
    out.push_str(close.trim());
    out
}

/// Moves every line but the first two spaces in, but not the lines of a text of many lines.
pub(super) fn indent(code: &str) -> String {
    let mut out = String::with_capacity(code.len());
    let (mut quote, mut skip) = (None, false);
    for c in code.chars() {
        out.push(c);
        if std::mem::take(&mut skip) {
            continue;
        }
        match (c, quote) {
            ('\\', Some(_)) => skip = true,
            ('\n', Some('`')) => {}
            ('\n', _) => {
                quote = None;
                out.push_str("  ");
            }
            (c, Some(q)) if c == q => quote = None,
            ('`' | '"' | '\'', None) => quote = Some(c),
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn js(source: &str) -> (String, Js) {
        let mut js = Js::default();
        let code = js.value(&Value::String(source.to_owned()));
        (code, js)
    }

    #[test]
    fn a_part_alone_keeps_its_type_and_a_text_around_it_makes_a_text() {
        assert_eq!(js("={{ $json.total }}").0, "$json.total");
        assert_eq!(js("={{ $json.a.b }}").0, "read(() => $json.a.b)");
        assert_eq!(js("=Hi {{ $json.name }}!").0, "`Hi ${text($json.name)}!`");
        assert_eq!(js("just text {{ no }}").0, "\"just text {{ no }}\"");
        assert_eq!(js("==ROW()-1").0, "\"=ROW()-1\"");
    }

    #[test]
    fn an_object_inside_a_part_does_not_end_it() {
        assert_eq!(js("={{ {a: {b: 1}} }}").0, "read(() => ({a: {b: 1}}))");
        assert_eq!(
            js("={{ {a: {b: $json.x}}}}").0,
            "read(() => ({a: {b: $json.x}}))"
        );
        assert_eq!(js("={{ \"}}\" }}").0, "read(() => \"}}\")");
    }

    #[test]
    fn the_methods_n_eight_n_adds_go_through_ext() {
        let (code, js) = js("={{ $json.name.toTitleCase().trim() }}");
        assert_eq!(code, "read(() => ext($json.name, \"toTitleCase\").trim())");
        assert!(js.helpers.contains("ext"));
        assert_eq!(
            self::js("={{ Math.max(1, 2) }}").0,
            "read(() => Math.max(1, 2))"
        );
        assert_eq!(
            self::js("={{ $('A').first().json.list.first() }}").0,
            "read(() => ext($('A').first().json.list, \"first\"))"
        );
    }

    #[test]
    fn what_it_reads_is_kept_and_what_is_missing_is_said() {
        let (_, js) = js("={{ $('Web').item.json.x + $env.KEY + $now.toISO() }}");
        assert!(js.steps.contains("Web") && js.env.contains("KEY") && js.uses_dates);
        assert!(js.pending.is_empty());
        assert!(
            !self::js("={{ $evaluateExpression('1') }}")
                .1
                .pending
                .is_empty()
        );
        assert!(!self::js("={{ $json. }}").1.pending.is_empty());
    }
}
