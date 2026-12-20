//! HTML helpers the standard nodes share (`html/sanitize@1`, `markdown/render@1`,
//! `html/to-text@1`): a tokenizer (html5ever's, which reads HTML as a browser does: entities,
//! unquoted attributes, raw text in `<script>`) and an allowlist sanitizer.
//!
//! The sanitizer writes its output from the tokens, never copying input text: every text and
//! attribute value is escaped again, only allowlisted elements and attributes are written, and
//! tags are balanced. So what it gives back holds no script, event handler, `style`, frame,
//! form, SVG or `MathML`, and no URL other than `http`, `https`, `mailto`, `tel` or a relative
//! one, whatever tricks the input plays (entities, tabs inside `javascript:`, broken tags).

use std::cell::RefCell;

use html5ever::tendril::StrTendril;
use html5ever::tokenizer::states::RawKind;
use html5ever::tokenizer::{
    BufferQueue, Tag, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer, TokenizerOpts,
};

/// One token of an HTML text, as the nodes need it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Tok {
    /// A start tag: its lower case name, its attributes (entities decoded) and whether it was
    /// written `<x/>`.
    Start(String, Vec<(String, String)>, bool),
    End(String),
    /// Text, entities decoded.
    Text(String),
}

impl Tok {
    /// The value of attribute `name` of a start tag.
    pub(crate) fn attr(&self, name: &str) -> Option<&str> {
        match self {
            Tok::Start(_, attrs, _) => attrs
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, v)| v.as_str()),
            _ => None,
        }
    }
}

#[derive(Default)]
struct Sink {
    toks: RefCell<Vec<Tok>>,
}

impl Sink {
    fn text(&self, text: &str) {
        let mut toks = self.toks.borrow_mut();
        if let Some(Tok::Text(last)) = toks.last_mut() {
            last.push_str(text);
        } else {
            toks.push(Tok::Text(text.to_owned()));
        }
    }

    fn tag(&self, tag: &Tag) -> TokenSinkResult<()> {
        let name = tag.name.to_string();
        if tag.kind == TagKind::EndTag {
            self.toks.borrow_mut().push(Tok::End(name));
            return TokenSinkResult::Continue;
        }
        let attrs = tag
            .attrs
            .iter()
            .map(|a| (a.name.local.to_string(), a.value.to_string()))
            .collect();
        let raw = if tag.self_closing {
            None
        } else {
            text_mode(&name)
        };
        self.toks
            .borrow_mut()
            .push(Tok::Start(name, attrs, tag.self_closing));
        match raw {
            Some(Mode::Raw(kind)) => TokenSinkResult::RawData(kind),
            Some(Mode::Plain) => TokenSinkResult::Plaintext,
            None => TokenSinkResult::Continue,
        }
    }
}

/// How a browser reads the text after a start tag that is not markup.
enum Mode {
    /// Raw text up to the matching end tag.
    Raw(RawKind),
    /// Plain text to the end of the document (`<plaintext>`).
    Plain,
}

/// How a browser reads what follows start tag `name`; `None` when it is markup.
fn text_mode(name: &str) -> Option<Mode> {
    match name {
        "script" => Some(Mode::Raw(RawKind::ScriptData)),
        "style" | "xmp" | "iframe" | "noembed" | "noframes" | "noscript" => {
            Some(Mode::Raw(RawKind::Rawtext))
        }
        "title" | "textarea" => Some(Mode::Raw(RawKind::Rcdata)),
        "plaintext" => Some(Mode::Plain),
        _ => None,
    }
}

impl TokenSink for Sink {
    type Handle = ();

    fn process_token(&self, token: Token, _line: u64) -> TokenSinkResult<()> {
        match token {
            Token::TagToken(tag) => return self.tag(&tag),
            Token::CharacterTokens(text) => self.text(&text),
            _ => {}
        }
        TokenSinkResult::Continue
    }
}

/// The tokens of `html` (comments, doctypes and NUL characters left out).
pub(crate) fn tokenize(html: &str) -> Vec<Tok> {
    let tokenizer = Tokenizer::new(Sink::default(), TokenizerOpts::default());
    let queue = BufferQueue::default();
    queue.push_back(StrTendril::from_slice(html));
    let _ = tokenizer.feed(&queue);
    tokenizer.end();
    tokenizer.sink.toks.take()
}

/// Elements dropped with everything inside them.
const DROP_WITH_CONTENT: &[&str] = &[
    "script",
    "style",
    "iframe",
    "object",
    "noscript",
    "template",
    "textarea",
    "select",
    "svg",
    "math",
    "title",
    "xmp",
    "noembed",
    "noframes",
    "frameset",
    "applet",
    "plaintext",
    "head",
];

/// Elements kept (with the attributes [`allowed_attr`] lets through).
const ALLOWED: &[&str] = &[
    "a",
    "abbr",
    "b",
    "blockquote",
    "br",
    "caption",
    "cite",
    "code",
    "dd",
    "del",
    "details",
    "div",
    "dl",
    "dt",
    "em",
    "figcaption",
    "figure",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "hr",
    "i",
    "img",
    "input",
    "ins",
    "kbd",
    "li",
    "mark",
    "ol",
    "p",
    "pre",
    "q",
    "s",
    "small",
    "span",
    "strong",
    "sub",
    "summary",
    "sup",
    "table",
    "tbody",
    "td",
    "tfoot",
    "th",
    "thead",
    "tr",
    "u",
    "ul",
];

/// Elements with no end tag.
const VOID: &[&str] = &["br", "hr", "img", "input"];

/// Schemes a link or an image may use; a relative URL is always allowed.
const LINK_SCHEMES: &[&str] = &["http", "https", "mailto", "tel"];
const IMAGE_SCHEMES: &[&str] = &["http", "https"];

/// `html` with only safe markup left (see the module doc); `<img>` dropped when not `images`.
pub(crate) fn sanitize(html: &str, images: bool) -> String {
    let mut out = String::with_capacity(html.len());
    let mut open: Vec<String> = Vec::new();
    let mut skip: Option<(String, usize)> = None;
    for tok in tokenize(html) {
        if let Some((name, depth)) = &mut skip {
            match &tok {
                Tok::Start(n, _, false) if n == name => *depth += 1,
                Tok::End(n) if n == name => *depth -= 1,
                _ => {}
            }
            if *depth == 0 {
                skip = None;
            }
            continue;
        }
        match tok {
            Tok::Text(text) => escape_into(&mut out, &text),
            Tok::Start(name, attrs, closed) => {
                if DROP_WITH_CONTENT.contains(&name.as_str()) {
                    if !closed {
                        skip = Some((name, 1));
                    }
                } else if kept(&name, &attrs, images) {
                    start_tag(&mut out, &name, &attrs);
                    if !VOID.contains(&name.as_str()) {
                        open.push(name);
                    }
                }
            }
            Tok::End(name) => close_to(&mut out, &mut open, &name),
        }
    }
    while let Some(name) = open.pop() {
        end_tag(&mut out, &name);
    }
    out
}

/// Whether start tag `name` is written: an allowlisted element, `<img>` only with `images`,
/// `<input>` only as a (disabled) checkbox, as Markdown task lists make.
fn kept(name: &str, attrs: &[(String, String)], images: bool) -> bool {
    ALLOWED.contains(&name)
        && (images || name != "img")
        && (name != "input"
            || attrs
                .iter()
                .any(|(a, v)| a == "type" && v.eq_ignore_ascii_case("checkbox")))
}

/// Closes the open elements down to the last `name`; an end tag with nothing open to match is
/// dropped.
fn close_to(out: &mut String, open: &mut Vec<String>, name: &str) {
    let Some(at) = open.iter().rposition(|n| n == name) else {
        return;
    };
    while open.len() > at {
        if let Some(inner) = open.pop() {
            end_tag(out, &inner);
        }
    }
}

fn end_tag(out: &mut String, name: &str) {
    out.push_str("</");
    out.push_str(name);
    out.push('>');
}

fn start_tag(out: &mut String, name: &str, attrs: &[(String, String)]) {
    out.push('<');
    out.push_str(name);
    let mut has_href = false;
    for (attr, value) in attrs {
        let Some(value) = allowed_attr(name, attr, value) else {
            continue;
        };
        has_href |= attr == "href";
        out.push(' ');
        out.push_str(attr);
        out.push_str("=\"");
        escape_into(out, value);
        out.push('"');
    }
    if name == "a" && has_href {
        out.push_str(" rel=\"nofollow noopener noreferrer\"");
    }
    if name == "input" {
        out.push_str(" type=\"checkbox\" disabled=\"\"");
    }
    out.push('>');
}

/// The value written for attribute `attr` of element `name`, `None` when it is dropped.
fn allowed_attr<'a>(name: &str, attr: &str, value: &'a str) -> Option<&'a str> {
    let value = value.trim();
    let ok = match (name, attr) {
        (_, "title" | "lang")
        | ("img", "alt")
        | ("abbr" | "th", "scope")
        | ("input", "checked")
        | ("details", "open") => true,
        (_, "dir") => matches!(value, "ltr" | "rtl" | "auto"),
        ("a", "href") | ("blockquote" | "q" | "del" | "ins", "cite") => {
            safe_url(value, LINK_SCHEMES)
        }
        ("img", "src") => safe_url(value, IMAGE_SCHEMES),
        ("img", "width" | "height") | ("td" | "th", "colspan" | "rowspan") | ("ol", "start") => {
            !value.is_empty() && value.len() <= 6 && value.bytes().all(|b| b.is_ascii_digit())
        }
        ("td" | "th", "align") => matches!(value, "left" | "center" | "right"),
        ("td" | "th", "style") => matches!(
            value.trim_end_matches(';').replace(' ', "").as_str(),
            "text-align:left" | "text-align:center" | "text-align:right"
        ),
        ("code" | "pre", "class") => value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b' ')),
        _ => false,
    };
    ok.then_some(value)
}

/// Whether `url` is relative or uses one of `schemes`. Browsers drop ASCII whitespace and
/// control characters inside a URL (`java\tscript:`), so the check does too.
pub(crate) fn safe_url(url: &str, schemes: &[&str]) -> bool {
    let cleaned: String = url
        .chars()
        .filter(|c| !c.is_ascii_whitespace() && !c.is_control())
        .collect();
    match cleaned.find([':', '/', '?', '#']) {
        Some(at) if cleaned[at..].starts_with(':') => {
            let scheme = cleaned[..at].to_ascii_lowercase();
            schemes.contains(&scheme.as_str())
        }
        _ => true,
    }
}

/// Appends `text` with `&`, `<`, `>`, `"` and `'` escaped (safe in text and in a quoted
/// attribute).
pub(crate) fn escape_into(out: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean(html: &str) -> String {
        sanitize(html, true)
    }

    #[test]
    fn scripts_handlers_and_dangerous_urls_go() {
        let cases = [
            ("<script>alert(1)</script>ok", "ok"),
            ("<SCRIPT SRC=//x.js></SCRIPT>ok", "ok"),
            ("<img src=x onerror=alert(1)>", "<img src=\"x\">"),
            ("<a href=\"javascript:alert(1)\">x</a>", "<a>x</a>"),
            ("<a href=\"java\tscript:alert(1)\">x</a>", "<a>x</a>"),
            ("<a href=\"&#106;avascript:alert(1)\">x</a>", "<a>x</a>"),
            ("<a href=\" JaVaScRiPt:alert(1)\">x</a>", "<a>x</a>"),
            ("<a href=\"data:text/html,x\">x</a>", "<a>x</a>"),
            ("<img src=\"data:image/png;base64,AA\">", "<img>"),
            ("<svg><script>alert(1)</script></svg>ok", "ok"),
            (
                "<math><mi xlink:href=\"javascript:1\">x</mi></math>ok",
                "ok",
            ),
            ("<iframe src=x></iframe>ok", "ok"),
            ("<style>*{}</style><p style=\"color:red\">a</p>", "<p>a</p>"),
            (
                "<noscript><p title=\"</noscript><img src=x onerror=alert(1)>\"></noscript>",
                "<img src=\"x\">&quot;&gt;",
            ),
            ("<!-- <script>x</script> -->ok", "ok"),
            ("<form action=x><input type=text name=q></form>", ""),
            (
                "<input type=checkbox checked onclick=x>",
                "<input checked=\"\" type=\"checkbox\" disabled=\"\">",
            ),
            ("<textarea><script>x</script></textarea>ok", "ok"),
            ("<b>open <i>both", "<b>open <i>both</i></b>"),
            ("</div>stray", "stray"),
            ("1 < 2 & \"q\"", "1 &lt; 2 &amp; &quot;q&quot;"),
            (
                "<a title='\"><script>' href=/x>y</a>",
                "<a title=\"&quot;&gt;&lt;script&gt;\" href=\"/x\" rel=\"nofollow noopener noreferrer\">y</a>",
            ),
        ];
        for (input, want) in cases {
            assert_eq!(clean(input), want, "{input}");
        }
    }

    #[test]
    fn safe_markup_stays() {
        let html =
            "<p>Hi <strong>there</strong> <a href=\"https://x.com/a?b=1&amp;c=2\">link</a></p>";
        assert_eq!(
            clean(html),
            "<p>Hi <strong>there</strong> <a href=\"https://x.com/a?b=1&amp;c=2\" rel=\"nofollow noopener noreferrer\">link</a></p>"
        );
        assert_eq!(sanitize("<img src=\"/a.png\" alt=\"a\">", false), "");
    }

    #[test]
    fn urls() {
        assert!(safe_url("/path:x", LINK_SCHEMES));
        assert!(safe_url("#top", LINK_SCHEMES));
        assert!(safe_url("mailto:a@b.c", LINK_SCHEMES));
        assert!(!safe_url("vbscript:x", LINK_SCHEMES));
    }
}
