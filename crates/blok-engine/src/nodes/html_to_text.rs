//! `html/to-text@1`: HTML as plain text (the text part of an e-mail, a search index): blocks on
//! their own lines, paragraphs and headings apart, list items as `- ` or `1. `, table cells joined
//! by ` | `, `<br>` as a line break, `<pre>` kept as written, images as their `alt`, and a link
//! followed by its URL in parentheses when the URL is not its text. Scripts, styles and the
//! `<head>` are left out; entities are decoded.

use std::fmt::Write as _;
use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, node, text};
use crate::stdlib_html::{Tok, safe_url, tokenize};

pub const ID: &str = "html/to-text@1";

/// Input `{html, links?}`; output `{text}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Turns HTML into readable plain text (e-mail text part, indexing): line breaks for blocks, lists, links with their URL.",
            "input": { "type": "object", "additionalProperties": false, "required": ["html"],
                "properties": {
                    "html": { "type": "string", "maxLength": 1_000_000 },
                    "links": { "type": "boolean", "default": true, "description": "Write a link's URL after its text." }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["text"],
                "properties": { "text": { "type": "string" } } }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

#[allow(clippy::unnecessary_wraps)] // a standard node's function has this signature (stdlib::Run)
fn run(input: &Value, _call: &Call<'_>) -> Result<Value, BlokError> {
    let links = input.get("links").and_then(Value::as_bool).unwrap_or(true);
    Ok(json!({ "text": to_text(text(input, "html"), links) }))
}

/// Elements whose content is not text a reader sees.
const HIDDEN: &[&str] = &[
    "script", "style", "head", "title", "template", "noscript", "iframe", "object", "svg",
    "select", "textarea",
];
/// Blocks set apart by a blank line.
const PARAGRAPHS: &[&str] = &[
    "p",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "ul",
    "ol",
    "table",
    "blockquote",
    "pre",
    "hr",
    "dl",
    "figure",
    "address",
    "form",
    "fieldset",
];
/// Blocks on their own line.
const LINES: &[&str] = &[
    "div",
    "li",
    "tr",
    "dt",
    "dd",
    "section",
    "article",
    "header",
    "footer",
    "nav",
    "aside",
    "main",
    "figcaption",
    "caption",
    "details",
    "summary",
    "body",
];

#[derive(Default)]
struct Writer {
    out: String,
    lists: Vec<Option<u64>>,
    links: Vec<(Option<String>, usize)>,
    pre: usize,
    hidden: usize,
}

impl Writer {
    /// Ends the current line, and leaves an empty one after it when `blank`.
    fn brk(&mut self, blank: bool) {
        while self.out.ends_with(' ') {
            self.out.pop();
        }
        if self.out.is_empty() {
            return;
        }
        let want = if blank { 2 } else { 1 };
        let have = self.out.len() - self.out.trim_end_matches('\n').len();
        for _ in have..want {
            self.out.push('\n');
        }
    }

    fn text(&mut self, text: &str) {
        if self.pre > 0 {
            self.out.push_str(text);
            return;
        }
        for (i, word) in text.split_ascii_whitespace().enumerate() {
            let space = i > 0 || text.starts_with(|c: char| c.is_ascii_whitespace());
            if space && !self.out.is_empty() && !self.out.ends_with([' ', '\n']) {
                self.out.push(' ');
            }
            self.out.push_str(word);
        }
        if text.ends_with(|c: char| c.is_ascii_whitespace())
            && !self.out.is_empty()
            && !self.out.ends_with([' ', '\n'])
        {
            self.out.push(' ');
        }
    }

    fn start(&mut self, tok: &Tok, name: &str) {
        if PARAGRAPHS.contains(&name) {
            self.brk(true);
        } else if LINES.contains(&name) {
            self.brk(false);
        }
        match name {
            "br" => self.out.push('\n'),
            "pre" => self.pre += 1,
            "ul" => self.lists.push(None),
            "ol" => {
                let first = tok.attr("start").and_then(|s| s.parse().ok()).unwrap_or(1);
                self.lists.push(Some(first));
            }
            "li" => self.item(),
            "td" | "th" if !self.out.is_empty() && !self.out.ends_with('\n') => {
                self.text(" | ");
            }
            "img" => {
                if let Some(alt) = tok.attr("alt").filter(|a| !a.trim().is_empty()) {
                    self.text(&format!(" {alt} "));
                }
            }
            "a" => self
                .links
                .push((tok.attr("href").map(str::to_owned), self.out.len())),
            _ => {}
        }
    }

    fn item(&mut self) {
        let depth = self.lists.len().saturating_sub(1);
        self.out.push_str(&"  ".repeat(depth));
        match self.lists.last_mut() {
            Some(Some(n)) => {
                let _ = write!(self.out, "{n}. ");
                *n += 1;
            }
            _ => self.out.push_str("- "),
        }
    }

    fn end(&mut self, name: &str, links: bool) {
        match name {
            "pre" => self.pre = self.pre.saturating_sub(1),
            "ul" | "ol" => {
                self.lists.pop();
            }
            "a" => self.link_end(links),
            _ => {}
        }
        if PARAGRAPHS.contains(&name) {
            self.brk(true);
        } else if LINES.contains(&name) {
            self.brk(false);
        }
    }

    /// After a link's text, its URL in parentheses when it says more than the text.
    fn link_end(&mut self, links: bool) {
        let Some((Some(href), at)) = self.links.pop() else {
            return;
        };
        let href = href.trim();
        let label = self.out.get(at..).unwrap_or_default().trim().to_owned();
        let bare = href
            .trim_start_matches("mailto:")
            .trim_start_matches("tel:");
        let shown = !href.is_empty()
            && !href.starts_with('#')
            && safe_url(href, &["http", "https", "mailto", "tel"]);
        if links && shown && label != href && label != bare {
            let sep = if label.is_empty() { "" } else { " " };
            while self.out.ends_with(' ') {
                self.out.pop();
            }
            let _ = write!(self.out, "{sep}({bare})");
        }
    }
}

/// `html` as plain text (see the module doc).
fn to_text(html: &str, links: bool) -> String {
    let mut w = Writer::default();
    for tok in tokenize(html) {
        match &tok {
            Tok::Start(name, _, closed) if HIDDEN.contains(&name.as_str()) => {
                if !closed {
                    w.hidden += 1;
                }
            }
            Tok::End(name) if HIDDEN.contains(&name.as_str()) => {
                w.hidden = w.hidden.saturating_sub(1);
            }
            _ if w.hidden > 0 => {}
            Tok::Start(name, _, _) => w.start(&tok, name),
            Tok::End(name) => w.end(name, links),
            Tok::Text(text) => w.text(text),
        }
    }
    tidy(&w.out)
}

/// Lines without trailing spaces, no more than one empty line in a row, nothing around.
fn tidy(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut empty = 0;
    for line in text.lines().map(str::trim_end) {
        if line.is_empty() {
            empty += 1;
            continue;
        }
        if !out.is_empty() {
            out.push_str(if empty > 0 { "\n\n" } else { "\n" });
        }
        empty = 0;
        out.push_str(line);
    }
    out
}
