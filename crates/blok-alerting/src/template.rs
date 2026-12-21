//! Annotation and label templates: the part of Prometheus' Go templates alert rules use.
//!
//! `{{ $labels.name }}` (or `{{ .Labels.name }}`), `{{ $value }}` (or `{{ .Value }}`) and
//! `{{ $externalLabels.name }}`, each optionally piped through one function: `humanize`,
//! `humanize1024`, `humanizePercentage`, `humanizeDuration`, `toUpper`, `toLower`, `title`.
//! Anything else is refused when the rule file loads, so a typo never reaches a notification.

use crate::format::{go_float, humanize, humanize_1024, humanize_duration, humanize_percentage};
use crate::labels::Labels;

/// A parsed template.
#[derive(Debug, Clone, PartialEq)]
pub struct Template {
    parts: Vec<Part>,
}

#[derive(Debug, Clone, PartialEq)]
enum Part {
    Text(String),
    Action { var: Var, func: Option<Func> },
}

#[derive(Debug, Clone, PartialEq)]
enum Var {
    Label(String),
    External(String),
    Value,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Func {
    Humanize,
    Humanize1024,
    HumanizePercentage,
    HumanizeDuration,
    ToUpper,
    ToLower,
    Title,
}

/// What a template reads.
#[derive(Debug, Clone, Copy)]
pub struct TemplateData<'a> {
    pub labels: &'a Labels,
    pub external_labels: &'a Labels,
    pub value: f64,
}

impl Template {
    /// Parses `text`, or says what in it is not understood.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut parts = Vec::new();
        let mut rest = text;
        while let Some(open) = rest.find("{{") {
            if open > 0 {
                parts.push(Part::Text(rest[..open].to_owned()));
            }
            let after = &rest[open + 2..];
            let close = after
                .find("}}")
                .ok_or_else(|| format!("unclosed `{{{{` in \"{text}\""))?;
            parts.push(parse_action(&after[..close])?);
            rest = &after[close + 2..];
        }
        if !rest.is_empty() {
            parts.push(Part::Text(rest.to_owned()));
        }
        Ok(Self { parts })
    }

    /// The text with every action filled in. A label the alert lacks reads as an empty string.
    pub fn render(&self, data: &TemplateData<'_>) -> String {
        let mut out = String::new();
        for part in &self.parts {
            match part {
                Part::Text(text) => out.push_str(text),
                Part::Action { var, func } => out.push_str(&render_action(var, *func, data)),
            }
        }
        out
    }
}

fn parse_action(raw: &str) -> Result<Part, String> {
    let inner = raw
        .trim()
        .trim_start_matches('-')
        .trim_end_matches('-')
        .trim();
    let (head, func) = match inner.split_once('|') {
        Some((head, func)) => (head.trim(), Some(parse_func(func.trim())?)),
        None => (inner, None),
    };
    let var = parse_var(head)?;
    Ok(Part::Action { var, func })
}

fn parse_var(head: &str) -> Result<Var, String> {
    if head == "$value" || head == ".Value" {
        return Ok(Var::Value);
    }
    for prefix in ["$labels.", ".Labels."] {
        if let Some(name) = head.strip_prefix(prefix) {
            return label_name(name).map(Var::Label);
        }
    }
    if let Some(name) = head.strip_prefix("$externalLabels.") {
        return label_name(name).map(Var::External);
    }
    Err(format!(
        "`{{{{ {head} }}}}` is not supported: use $labels.<name>, $externalLabels.<name> or $value"
    ))
}

fn label_name(name: &str) -> Result<String, String> {
    if crate::labels::valid_label_name(name) {
        Ok(name.to_owned())
    } else {
        Err(format!("\"{name}\" is not a label name"))
    }
}

fn parse_func(name: &str) -> Result<Func, String> {
    Ok(match name {
        "humanize" => Func::Humanize,
        "humanize1024" => Func::Humanize1024,
        "humanizePercentage" => Func::HumanizePercentage,
        "humanizeDuration" => Func::HumanizeDuration,
        "toUpper" => Func::ToUpper,
        "toLower" => Func::ToLower,
        "title" => Func::Title,
        other => {
            return Err(format!(
                "template function \"{other}\" is not supported (humanize, humanize1024, humanizePercentage, humanizeDuration, toUpper, toLower, title)"
            ));
        }
    })
}

fn render_action(var: &Var, func: Option<Func>, data: &TemplateData<'_>) -> String {
    let text = |labels: &Labels, name: &str| labels.get(name).cloned().unwrap_or_default();
    match var {
        Var::Value => match func {
            Some(Func::Humanize) => humanize(data.value),
            Some(Func::Humanize1024) => humanize_1024(data.value),
            Some(Func::HumanizePercentage) => humanize_percentage(data.value),
            Some(Func::HumanizeDuration) => humanize_duration(data.value),
            Some(f) => apply_text(f, &go_float(data.value)),
            None => go_float(data.value),
        },
        Var::Label(name) => apply_opt(func, &text(data.labels, name)),
        Var::External(name) => apply_opt(func, &text(data.external_labels, name)),
    }
}

/// A label value through a function: the humanize ones read it as a number, as Go's do.
fn apply_opt(func: Option<Func>, value: &str) -> String {
    let Some(func) = func else {
        return value.to_owned();
    };
    let number = || value.trim().parse::<f64>().ok();
    match func {
        Func::Humanize => number().map_or_else(|| value.to_owned(), humanize),
        Func::Humanize1024 => number().map_or_else(|| value.to_owned(), humanize_1024),
        Func::HumanizePercentage => number().map_or_else(|| value.to_owned(), humanize_percentage),
        Func::HumanizeDuration => number().map_or_else(|| value.to_owned(), humanize_duration),
        other => apply_text(other, value),
    }
}

fn apply_text(func: Func, value: &str) -> String {
    match func {
        Func::ToUpper => value.to_uppercase(),
        Func::ToLower => value.to_lowercase(),
        Func::Title => value
            .split(' ')
            .map(|word| {
                let mut chars = word.chars();
                chars.next().map_or_else(String::new, |first| {
                    first.to_uppercase().chain(chars).collect::<String>()
                })
            })
            .collect::<Vec<_>>()
            .join(" "),
        _ => value.to_owned(),
    }
}
