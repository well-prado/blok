//! Writes a changed JSON document into the text it came from (BLOK-442): what did not change keeps
//! its bytes (order, spaces, escapes, line ends), what is new is written the way the file is.
use std::collections::BTreeMap;
use std::ops::Range;

use serde_json::Value;

/// A new value longer than this goes on lines of its own.
const WIDTH: usize = 100;
/// Longer lists are compared in order, not each item with every other.
const MOST_COMPARED: usize = 2000;

/// `old` with the content of `new`, changed only where the two differ. The order of keys in `new`
/// counts only for the ones `old` does not have.
///
/// # Errors
/// When either text is not JSON.
pub fn merge(old: &str, new: &str) -> Result<String, serde_json::Error> {
    let (old_value, new_value): (Value, Value) =
        (serde_json::from_str(old)?, serde_json::from_str(new)?);
    if same(&old_value, &new_value) {
        return Ok(old.to_owned());
    }
    let (from, to) = (Node::read(old), Node::read(new));
    let style = Style::of(old, &from);
    let merger = Merger { old, new, style };
    let mut out = old.get(..from.span.start).unwrap_or_default().to_owned();
    let start = out.len();
    merger.write(&from, &to, &mut out);
    let written: Option<Value> = serde_json::from_str(out.get(start..).unwrap_or_default()).ok();
    if !written.is_some_and(|written| same(&written, &new_value)) {
        // Never a file that says something else than what was asked.
        out.truncate(start);
        merger.render(&to, "", &mut out);
    }
    out.push_str(old.get(from.span.end..).unwrap_or_default());
    Ok(out)
}

/// Makes in `doc` the changes that turn `before` into `after`. What the two agree on stays as `doc`
/// says it, so a default one of them spells out is not written.
pub fn carry(doc: &mut Value, before: &Value, after: &Value) {
    let (Value::Object(old), Value::Object(new)) = (before, after) else {
        doc.clone_from(after);
        return;
    };
    let Value::Object(doc) = doc else {
        doc.clone_from(after);
        return;
    };
    doc.retain(|key, _| new.contains_key(key) || !old.contains_key(key));
    for (key, value) in new {
        match (old.get(key), doc.get_mut(key)) {
            (Some(was), _) if was == value => {}
            (Some(was), Some(here)) => carry(here, was, value),
            _ => {
                doc.insert(key.clone(), value.clone());
            }
        }
    }
}

/// Whether two values are one to a browser, which writes `1.0` as `1` and keeps 53 bits of a
/// number.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x == y || x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(x, y)| same(x, y))
        }
        (Value::Object(x), Value::Object(y)) => {
            let equal = |(key, x): (&String, &Value)| y.get(key).is_some_and(|y| same(x, y));
            x.len() == y.len() && x.iter().all(equal)
        }
        _ => a == b,
    }
}

/// A value and where it is written.
struct Node {
    span: Range<usize>,
    value: Value,
    kind: Kind,
}

enum Kind {
    Scalar,
    Array(Vec<Item>),
    Object(Vec<Item>),
}

/// An item of an array, or a key and its value.
struct Item {
    /// Empty in an array.
    key: String,
    /// Where the key is written; `None` in an array.
    key_span: Option<Range<usize>>,
    /// The key included.
    span: Range<usize>,
    node: Node,
}

impl Node {
    fn read(text: &str) -> Self {
        let bytes = text.as_bytes();
        Scan { text, bytes, at: 0 }.value()
    }

    fn items(&self) -> &[Item] {
        match &self.kind {
            Kind::Scalar => &[],
            Kind::Array(items) | Kind::Object(items) => items,
        }
    }
}

/// Reads a text `serde_json` already accepted.
struct Scan<'t> {
    text: &'t str,
    bytes: &'t [u8],
    at: usize,
}

impl Scan<'_> {
    fn peek(&mut self) -> Option<u8> {
        while let Some(byte) = self.bytes.get(self.at).copied() {
            if !byte.is_ascii_whitespace() && byte != b',' && byte != b':' {
                return Some(byte);
            }
            self.at += 1;
        }
        None
    }

    fn value(&mut self) -> Node {
        let first = self.peek();
        let start = self.at;
        let kind = match first {
            Some(b'{') => Kind::Object(self.items(b'}')),
            Some(b'[') => Kind::Array(self.items(b']')),
            _ => {
                self.scalar();
                Kind::Scalar
            }
        };
        let span = start..self.at;
        let raw = self.text.get(span.clone()).unwrap_or_default();
        let value = serde_json::from_str(raw).unwrap_or_default();
        Node { span, value, kind }
    }

    fn items(&mut self, close: u8) -> Vec<Item> {
        self.at += 1;
        let mut items = Vec::new();
        while let Some(byte) = self.peek() {
            if byte == close {
                self.at += 1;
                break;
            }
            let start = self.at;
            let mut key = String::new();
            let mut key_span = None;
            if close == b'}' {
                self.scalar();
                let raw = self.text.get(start..self.at).unwrap_or_default();
                key = serde_json::from_str(raw).unwrap_or_default();
                key_span = Some(start..self.at);
            }
            let node = self.value();
            if self.at == start {
                break;
            }
            let span = start..self.at;
            items.push(Item {
                key,
                key_span,
                span,
                node,
            });
        }
        items
    }

    fn scalar(&mut self) {
        if self.bytes.get(self.at) != Some(&b'"') {
            while let Some(byte) = self.bytes.get(self.at)
                && !matches!(byte, b',' | b']' | b'}')
                && !byte.is_ascii_whitespace()
            {
                self.at += 1;
            }
            return;
        }
        self.at += 1;
        while let Some(byte) = self.bytes.get(self.at) {
            self.at += if *byte == b'\\' { 2 } else { 1 };
            if *byte == b'"' {
                break;
            }
        }
    }
}

/// How the file is written.
struct Style {
    line: &'static str,
    /// One step in; `None` when the file is one line.
    indent: Option<String>,
    colon: &'static str,
    comma: &'static str,
    /// Between an object's braces and its keys on one line; `None` when no object with keys is
    /// on one line.
    pad: Option<&'static str>,
}

impl Style {
    fn of(text: &str, root: &Node) -> Self {
        let mut style = Self {
            line: if text.contains("\r\n") { "\r\n" } else { "\n" },
            indent: None,
            colon: ": ",
            comma: ", ",
            pad: None,
        };
        let inner = root
            .items()
            .first()
            .map(|item| indent_at(text, item.span.start));
        let own_lines = text
            .get(root.span.clone())
            .is_some_and(|raw| raw.contains('\n'));
        if own_lines || root.items().is_empty() {
            let step = inner.filter(|step| !step.is_empty()).unwrap_or("  ");
            style.indent = Some(step.to_owned());
        } else {
            let tight = |mark: &str| !text.contains(mark);
            style.colon = if tight("\": ") { ":" } else { ": " };
            style.comma = if tight(", ") { "," } else { ", " };
            style.pad = Some("");
        }
        if root.items().is_empty() {
            style.pad = Some(" ");
        }
        style.look(text, root);
        style
    }

    /// Finds an object with keys on one line.
    fn look(&mut self, text: &str, node: &Node) -> bool {
        let raw = text.get(node.span.clone()).unwrap_or_default();
        if matches!(node.kind, Kind::Object(_)) && !node.items().is_empty() && !raw.contains('\n') {
            self.pad = Some(if raw.starts_with("{ ") { " " } else { "" });
            return true;
        }
        node.items().iter().any(|item| self.look(text, &item.node))
    }
}

/// The blanks at the start of the line `at` is on.
fn indent_at(text: &str, at: usize) -> &str {
    let before = text.get(..at).unwrap_or_default();
    let line = before.rfind('\n').map_or(0, |end| end + 1);
    let line = text.get(line..).unwrap_or_default();
    let end = line.find(|c| c != ' ' && c != '\t').unwrap_or(0);
    line.get(..end).unwrap_or_default()
}

/// What an item of the new list is made from.
struct Slot<'n> {
    from: Option<usize>,
    /// `None`: an item of the old list as it is.
    to: Option<&'n Item>,
}

struct Merger<'t> {
    old: &'t str,
    new: &'t str,
    style: Style,
}

impl Merger<'_> {
    fn old(&self, span: Range<usize>) -> &str {
        self.old.get(span).unwrap_or_default()
    }

    /// `from` with the content of `to`.
    fn write(&self, from: &Node, to: &Node, out: &mut String) {
        if same(&from.value, &to.value) {
            out.push_str(self.old(from.span.clone()));
            return;
        }
        let slots = match (&from.kind, &to.kind) {
            (Kind::Array(old), Kind::Array(new)) if !old.is_empty() && !new.is_empty() => {
                items(old, new)
            }
            (Kind::Object(old), Kind::Object(new)) if !old.is_empty() && !new.is_empty() => {
                keys(old, new)
            }
            _ => {
                let indent = indent_at(self.old, from.span.start);
                self.render(to, indent, out);
                return;
            }
        };
        self.list(from, &slots, out);
    }

    /// The items of `slots` in the brackets, with the gaps, of `from`.
    fn list(&self, from: &Node, slots: &[Slot<'_>], out: &mut String) {
        let old = from.items();
        let (Some(first), Some(last)) = (old.first(), old.last()) else {
            return;
        };
        let open = self.old(from.span.start..first.span.start);
        let lead = open.get(1..).unwrap_or_default();
        let own_lines = lead.contains('\n');
        let between = |at: usize| match (old.get(at), old.get(at + 1)) {
            (Some(one), Some(next)) => Some(self.old(one.span.end..next.span.start)),
            _ => None,
        };
        let usual = match between(0) {
            // A blank line after the first item says nothing of the others.
            _ if own_lines => format!(",{}{}", self.style.line, last_line(lead)),
            Some(gap) => gap.to_owned(),
            None => self.style.comma.to_owned(),
        };
        out.push_str(open);
        let mut before: Option<usize> = None;
        for (index, slot) in slots.iter().enumerate() {
            if index > 0 {
                let next_to = before.filter(|at| slot.from == Some(at + 1));
                out.push_str(next_to.and_then(between).unwrap_or(&usual));
            }
            self.item(slot, old, first, out);
            before = slot.from;
        }
        out.push_str(self.old(last.span.end..from.span.end));
    }

    fn item(&self, slot: &Slot<'_>, old: &[Item], first: &Item, out: &mut String) {
        match (slot.from.and_then(|at| old.get(at)), slot.to) {
            (Some(from), Some(to)) => {
                out.push_str(self.old(from.span.start..from.node.span.start));
                self.write(&from.node, &to.node, out);
            }
            (Some(from), None) => out.push_str(self.old(from.span.clone())),
            (None, Some(to)) => {
                self.key(to, out);
                self.render(&to.node, indent_at(self.old, first.span.start), out);
            }
            (None, None) => {}
        }
    }

    fn key(&self, item: &Item, out: &mut String) {
        if item.key_span.is_some() {
            out.push_str(&Value::from(item.key.as_str()).to_string());
            out.push_str(self.style.colon);
        }
    }

    /// A value the file did not have, on a line that starts with `indent`.
    fn render(&self, node: &Node, indent: &str, out: &mut String) {
        let (open, close) = match node.kind {
            Kind::Scalar => {
                out.push_str(self.new.get(node.span.clone()).unwrap_or_default());
                return;
            }
            Kind::Array(_) => ('[', ']'),
            Kind::Object(_) => ('{', '}'),
        };
        let mut short = String::new();
        self.one_line(node, &mut short);
        let step = self.style.indent.as_deref();
        let all_open = self.style.pad.is_none() && has_keys(node);
        let fits = !all_open && indent.len() + short.chars().count() <= WIDTH;
        let (Some(step), false) = (step, fits || node.items().is_empty()) else {
            out.push_str(&short);
            return;
        };
        let inner = format!("{indent}{step}");
        out.push(open);
        for (index, item) in node.items().iter().enumerate() {
            out.push_str(if index > 0 { "," } else { "" });
            out.push_str(self.style.line);
            out.push_str(&inner);
            self.key(item, out);
            self.render(&item.node, &inner, out);
        }
        out.push_str(self.style.line);
        out.push_str(indent);
        out.push(close);
    }

    fn one_line(&self, node: &Node, out: &mut String) {
        let (open, close, pad) = match node.kind {
            Kind::Scalar => {
                out.push_str(self.new.get(node.span.clone()).unwrap_or_default());
                return;
            }
            Kind::Array(_) => ('[', ']', ""),
            Kind::Object(_) => ('{', '}', self.style.pad.unwrap_or(" ")),
        };
        let pad = if node.items().is_empty() { "" } else { pad };
        out.push(open);
        out.push_str(pad);
        for (index, item) in node.items().iter().enumerate() {
            out.push_str(if index > 0 { self.style.comma } else { "" });
            self.key(item, out);
            self.one_line(&item.node, out);
        }
        out.push_str(pad);
        out.push(close);
    }
}

/// The blanks after the last line end of `gap`.
fn last_line(gap: &str) -> &str {
    gap.rsplit('\n').next().unwrap_or_default()
}

fn has_keys(node: &Node) -> bool {
    let own = matches!(node.kind, Kind::Object(_)) && !node.items().is_empty();
    own || node.items().iter().any(|item| has_keys(&item.node))
}

/// The keys in the order of the file; a new one goes after the key it follows in `new`.
fn keys<'n>(old: &[Item], new: &'n [Item]) -> Vec<Slot<'n>> {
    let wanted: BTreeMap<&str, &Item> = new.iter().map(|item| (item.key.as_str(), item)).collect();
    // A key written twice has the value of the last one.
    let counts: BTreeMap<&str, usize> = (old.iter().enumerate())
        .map(|(at, item)| (item.key.as_str(), at))
        .collect();
    let mut order: Vec<(&str, Slot<'n>)> = Vec::new();
    for (at, item) in old.iter().enumerate() {
        if let Some(to) = wanted.get(item.key.as_str()) {
            let last = counts.get(item.key.as_str()) == Some(&at);
            let slot = Slot {
                from: Some(at),
                to: last.then_some(*to),
            };
            order.push((item.key.as_str(), slot));
        }
    }
    let mut place = 0;
    for item in new {
        let known = order.iter().rposition(|(key, _)| *key == item.key);
        if let Some(at) = known {
            place = at + 1;
            continue;
        }
        let slot = Slot {
            from: None,
            to: Some(item),
        };
        order.insert(place, (item.key.as_str(), slot));
        place += 1;
    }
    order.into_iter().map(|(_, slot)| slot).collect()
}

/// Which old item each new one is: an equal one, else one with its `name`, else the one in its
/// place among what is left.
fn items<'n>(old: &[Item], new: &'n [Item]) -> Vec<Slot<'n>> {
    let mut from: Vec<Option<usize>> = vec![None; new.len()];
    let mut free = vec![true; old.len()];
    let mut pair = |matches: &dyn Fn(&Value, &Value) -> bool, from: &mut Vec<Option<usize>>| {
        for (at, item) in new.iter().enumerate() {
            let fits = |i: usize| {
                let one = old.get(i).filter(|_| free.get(i) == Some(&true));
                one.is_some_and(|one| matches(&one.node.value, &item.node.value))
            };
            let Some(slot) = from.get_mut(at).filter(|slot| slot.is_none()) else {
                continue;
            };
            let near = fits(at).then_some(at);
            let far = || (0..old.len().min(MOST_COMPARED)).find(|i| fits(*i));
            let Some(found) = near.or_else(far) else {
                continue;
            };
            *slot = Some(found);
            if let Some(free) = free.get_mut(found) {
                *free = false;
            }
        }
    };
    pair(&same, &mut from);
    pair(
        &|a, b| a["name"].is_string() && a["name"] == b["name"],
        &mut from,
    );
    pair_in_place(old, new, &mut from);
    let slots = from.into_iter().zip(new);
    slots
        .map(|(from, to)| Slot { from, to: Some(to) })
        .collect()
}

/// A renamed or rewritten item is the old one when its neighbours are the old one's.
fn pair_in_place(old: &[Item], new: &[Item], from: &mut [Option<usize>]) {
    for at in 0..new.len() {
        if from.get(at).copied().flatten().is_some() {
            continue;
        }
        let before = at
            .checked_sub(1)
            .and_then(|b| from.get(b).copied().flatten());
        let guess = if at == 0 {
            Some(0)
        } else {
            before.map(|b| b + 1)
        };
        let Some(guess) = guess.filter(|g| !from.contains(&Some(*g))) else {
            continue;
        };
        let one_kind = |a: &Kind, b: &Kind| std::mem::discriminant(a) == std::mem::discriminant(b);
        let pair = old.get(guess).zip(new.get(at));
        if pair.is_some_and(|(a, b)| one_kind(&a.node.kind, &b.node.kind))
            && let Some(slot) = from.get_mut(at)
        {
            *slot = Some(guess);
        }
    }
}

/// A text in a document: a key, or a value and the key it is under (`""` in an array).
pub enum Text<'t> {
    Key(&'t str),
    Value { key: &'t str, text: &'t str },
}

/// `source` with every key and text `change` answers for taking that answer; `None` when nothing
/// changes. The rest keeps its bytes.
///
/// # Errors
/// When `source` is not JSON.
pub fn rewrite(
    source: &str,
    change: &dyn Fn(&Text<'_>) -> Option<String>,
) -> Result<Option<String>, serde_json::Error> {
    let _: serde::de::IgnoredAny = serde_json::from_str(source)?;
    let mut found = Vec::new();
    texts(&Node::read(source), "", change, &mut found);
    if found.is_empty() {
        return Ok(None);
    }
    let (mut out, mut at) = (String::with_capacity(source.len()), 0);
    for (span, text) in found {
        out.push_str(source.get(at..span.start).unwrap_or_default());
        out.push_str(&Value::from(text).to_string());
        at = span.end;
    }
    out.push_str(source.get(at..).unwrap_or_default());
    Ok(Some(out))
}

fn texts(
    node: &Node,
    key: &str,
    change: &dyn Fn(&Text<'_>) -> Option<String>,
    found: &mut Vec<(Range<usize>, String)>,
) {
    if let Some(text) = node.value.as_str()
        && let Some(new) = change(&Text::Value { key, text })
    {
        found.push((node.span.clone(), new));
    }
    for item in node.items() {
        if let Some(span) = &item.key_span
            && let Some(new) = change(&Text::Key(&item.key))
        {
            found.push((span.clone(), new));
        }
        texts(&item.node, &item.key, change, found);
    }
}

#[cfg(test)]
#[path = "json_merge_tests.rs"]
mod tests;
