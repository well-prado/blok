//! Templates, `templates/<name>` (`emails/welcome.html`), for `render/template@1`: a small part
//! of Mustache. `{{a.b}}` is a value, escaped in an `.html`, `.htm`, `.xml` or `.svg` template;
//! `{{{a.b}}}` is never escaped; `{{#list}}…{{/list}}` repeats for each item of a list (or once
//! for any other value that is not empty), with the item's fields and `{{.}}` in reach;
//! `{{^x}}…{{/x}}` shows when `x` is missing or empty. A template is parsed when the engine is
//! built, so a broken one stops the build.
//! shortcut: no partials, lambdas or custom delimiters; add them when a template needs them.

use std::collections::BTreeMap;

use blok_domain::{Problem, Step, Workflow};
use serde_json::Value;

use crate::queries::visit;

/// The system node that renders a template.
pub(crate) const TEMPLATE_NODE: &str = "render/template@1";

#[derive(Debug, Clone, PartialEq, Eq)]
enum Part {
    Text(String),
    Value {
        path: Vec<String>,
        raw: bool,
    },
    Section {
        path: Vec<String>,
        inverted: bool,
        body: Vec<Part>,
    },
}

/// A parsed template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Template {
    parts: Vec<Part>,
    escape: bool,
}

/// An open section: its tag, whether it is inverted, and what it holds so far.
type Open = (String, bool, Vec<Part>);

/// Parses `text`; `name` picks escaping by its extension.
pub fn parse(name: &str, text: &str) -> Result<Template, String> {
    let escape = [".html", ".htm", ".xml", ".svg"]
        .iter()
        .any(|ext| name.ends_with(ext));
    let mut stack: Vec<Open> = vec![(String::new(), false, Vec::new())];
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        push_text(&mut stack, &rest[..start]);
        let after = &rest[start + 2..];
        let (tag, raw, used) = match after.strip_prefix('{') {
            Some(inner) => inner.find("}}}").map(|end| (&inner[..end], true, end + 4)),
            None => after.find("}}").map(|end| (&after[..end], false, end + 2)),
        }
        .ok_or_else(|| format!("a tag at byte {start} is never closed"))?;
        rest = &after[used..];
        tag_part(&mut stack, tag.trim(), raw)?;
    }
    push_text(&mut stack, rest);
    match stack.pop() {
        Some((_, _, parts)) if stack.is_empty() => Ok(Template { parts, escape }),
        Some((tag, ..)) => Err(format!("{{{{#{tag}}}}} is never closed")),
        None => Err("empty template stack".to_owned()),
    }
}

fn push_text(stack: &mut [Open], text: &str) {
    if let (false, Some((.., parts))) = (text.is_empty(), stack.last_mut()) {
        parts.push(Part::Text(text.to_owned()));
    }
}

fn tag_part(stack: &mut Vec<Open>, tag: &str, raw: bool) -> Result<(), String> {
    let path = |name: &str| -> Vec<String> {
        match name.trim() {
            "." => vec![".".to_owned()],
            name => name.split('.').map(str::to_owned).collect(),
        }
    };
    let part = match (raw, tag.chars().next()) {
        (false, Some(c @ ('#' | '^'))) => {
            stack.push((tag[1..].trim().to_owned(), c == '^', Vec::new()));
            return Ok(());
        }
        (false, Some('/')) => {
            let name = tag[1..].trim();
            match stack.pop() {
                Some((open, inverted, body)) if !stack.is_empty() && open == name => {
                    Part::Section {
                        path: path(name),
                        inverted,
                        body,
                    }
                }
                _ => return Err(format!("{{{{/{name}}}}} closes no open {{{{#{name}}}}}")),
            }
        }
        _ => Part::Value {
            path: path(tag),
            raw,
        },
    };
    if let Some((.., parts)) = stack.last_mut() {
        parts.push(part);
    }
    Ok(())
}

impl Template {
    /// The text, with values from `data`; a missing value renders as nothing.
    pub fn render(&self, data: &Value) -> String {
        let mut out = String::new();
        render(&self.parts, &mut vec![data], self.escape, &mut out);
        out
    }
}

fn render<'a>(parts: &'a [Part], scopes: &mut Vec<&'a Value>, escape: bool, out: &mut String) {
    for part in parts {
        match part {
            Part::Text(text) => out.push_str(text),
            Part::Value { path, raw } => {
                let text = match lookup(path, scopes) {
                    None | Some(Value::Null) => String::new(),
                    Some(Value::String(s)) => s.clone(),
                    Some(other) => other.to_string(),
                };
                out.push_str(&if escape && !raw {
                    escape_html(&text)
                } else {
                    text
                });
            }
            Part::Section {
                path,
                inverted,
                body,
            } => {
                let value = lookup(path, scopes);
                let items: Vec<&Value> = match value {
                    None | Some(Value::Null | Value::Bool(false)) => vec![],
                    Some(Value::String(s)) if s.is_empty() => vec![],
                    Some(Value::Array(list)) => list.iter().collect(),
                    Some(other) => vec![other],
                };
                if *inverted {
                    if items.is_empty() {
                        render(body, scopes, escape, out);
                    }
                    continue;
                }
                for item in items {
                    scopes.push(item);
                    render(body, scopes, escape, out);
                    scopes.pop();
                }
            }
        }
    }
}

/// `.` is the innermost scope; otherwise the first scope, from the innermost, holding the
/// path's first key.
fn lookup<'a>(path: &[String], scopes: &[&'a Value]) -> Option<&'a Value> {
    let (first, rest) = path.split_first()?;
    if first == "." {
        return scopes.last().copied();
    }
    let found = scopes.iter().rev().find_map(|scope| scope.get(first))?;
    rest.iter().try_fold(found, |value, key| value.get(key))
}

fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// Parses every template; one that does not parse is a problem named by its file.
pub fn named_templates(
    texts: &BTreeMap<String, String>,
) -> (BTreeMap<String, Template>, Vec<Problem>) {
    let mut problems = Vec::new();
    let parsed = texts
        .iter()
        .filter_map(|(name, text)| match parse(name, text) {
            Ok(template) => Some((name.clone(), template)),
            Err(why) => {
                let line = format!("templates/{name}: {why}");
                let mut problem = Problem::new("bad-template", "Fix the file.", line);
                problem.file = Some(format!("templates/{name}"));
                problems.push(problem);
                None
            }
        })
        .collect();
    (parsed, problems)
}

/// Each `render/template@1` step names a template that exists.
pub fn check_templates(
    workflows: &[(String, Workflow)],
    templates: &BTreeMap<String, Template>,
) -> Vec<Problem> {
    let mut problems = Vec::new();
    for (id, wf) in workflows {
        visit(&wf.steps, &mut |step: &Step| {
            if step.node != TEMPLATE_NODE {
                return;
            }
            let name = step
                .inputs
                .iter()
                .find(|(k, _)| *k == "template")
                .map(|(_, v)| v);
            let why = match name {
                Some(Value::String(name)) if templates.contains_key(name) => return,
                Some(Value::String(name)) if !name.contains("${") => {
                    format!("there is no templates/{name}.")
                }
                _ => "\"template\" must name a file in templates/ (`emails/welcome.html`)."
                    .to_owned(),
            };
            let hint = "Name a file of the templates/ folder.";
            let line = format!("{id}: step \"{}\": {why}", step.name);
            let mut problem = Problem::new("bad-template", hint, line).placed(workflows);
            problem.field = Some("inputs.template".to_owned());
            problems.push(problem);
        });
    }
    problems
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn render(name: &str, text: &str, data: &Value) -> String {
        parse(name, text).map_or_else(|e| e, |t| t.render(data))
    }

    #[test]
    fn values_lists_and_empty_sections_render_and_html_is_escaped() {
        let data = json!({ "name": "<Ana & Bia>", "order": { "id": 7 },
            "items": [{ "sku": "pen", "qty": 2 }, { "sku": "ink", "qty": 1 }], "none": [], "tags": ["a", "b"] });
        let text = "Hi {{ name }} {{{name}}} #{{order.id}}:{{#items}} {{sku}}x{{qty}} for {{name}};{{/items}}\
                    {{^none}} no-none{{/none}}{{#none}}never{{/none}}{{^items}}never{{/items}} {{#tags}}[{{.}}]{{/tags}}{{missing}}";
        assert_eq!(
            render("mail.html", text, &data),
            "Hi &lt;Ana &amp; Bia&gt; <Ana & Bia> #7: penx2 for &lt;Ana &amp; Bia&gt;; inkx1 for &lt;Ana &amp; Bia&gt;; no-none [a][b]"
        );
        assert_eq!(render("mail.txt", "{{name}}", &data), "<Ana & Bia>");
    }

    #[test]
    fn a_broken_template_is_refused() {
        for (text, why) in [
            ("{{#a}}x", "{{#a}} is never closed"),
            ("{{#a}}x{{/b}}", "{{/b}} closes no open {{#b}}"),
            ("x {{name", "never closed"),
            ("{{/a}}", "{{/a}} closes no open"),
        ] {
            let err = parse("t.html", text).err().unwrap_or_default();
            assert!(err.contains(why), "{text}: {err}");
        }
    }
}
