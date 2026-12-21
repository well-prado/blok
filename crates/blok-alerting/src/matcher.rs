//! Label matchers (`=`, `!=`, `=~`, `!~`), as silences and Alertmanager write them. A regular
//! expression is anchored at both ends, and a label the alert lacks reads as the empty string.

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::labels::{Labels, valid_label_name};

/// How a matcher compares.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MatchOp {
    #[serde(rename = "=")]
    Equal,
    #[serde(rename = "!=")]
    NotEqual,
    #[serde(rename = "=~")]
    Regex,
    #[serde(rename = "!~")]
    NotRegex,
}

impl MatchOp {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Equal => "=",
            Self::NotEqual => "!=",
            Self::Regex => "=~",
            Self::NotRegex => "!~",
        }
    }
}

/// One matcher: `{ "name": "severity", "op": "=~", "value": "critical|warning" }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Matcher {
    pub name: String,
    #[serde(default = "default_op")]
    pub op: MatchOp,
    pub value: String,
}

fn default_op() -> MatchOp {
    MatchOp::Equal
}

impl Matcher {
    pub fn new(name: &str, op: MatchOp, value: &str) -> Self {
        Self {
            name: name.to_owned(),
            op,
            value: value.to_owned(),
        }
    }

    /// Parses `name="value"`, `name!="v"`, `name=~"a|b"` or `name!~"a.*"` (quotes optional).
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        let at = text
            .find(['=', '!'])
            .ok_or_else(|| format!("\"{text}\" is not a matcher (name=\"value\")"))?;
        let name = text[..at].trim();
        let rest = &text[at..];
        let (op, value) = [
            ("=~", MatchOp::Regex),
            ("!~", MatchOp::NotRegex),
            ("!=", MatchOp::NotEqual),
            ("=", MatchOp::Equal),
        ]
        .into_iter()
        .find_map(|(sym, op)| rest.strip_prefix(sym).map(|v| (op, v)))
        .ok_or_else(|| format!("\"{text}\" has no operator (=, !=, =~, !~)"))?;
        let value = value.trim();
        let value = value
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .unwrap_or(value);
        let matcher = Self::new(name, op, value);
        matcher.compile()?;
        Ok(matcher)
    }

    /// Checks the name and the regular expression, and returns the matcher ready to apply.
    pub fn compile(&self) -> Result<CompiledMatcher, String> {
        if !valid_label_name(&self.name) {
            return Err(format!("\"{}\" is not a label name", self.name));
        }
        let regex = match self.op {
            MatchOp::Regex | MatchOp::NotRegex => Some(
                Regex::new(&format!("^(?:{})$", self.value))
                    .map_err(|e| format!("matcher {}: {e}", self.name))?,
            ),
            MatchOp::Equal | MatchOp::NotEqual => None,
        };
        Ok(CompiledMatcher {
            matcher: self.clone(),
            regex,
        })
    }
}

impl std::fmt::Display for Matcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}{}{:?}", self.name, self.op.as_str(), self.value)
    }
}

/// A matcher with its regular expression built.
#[derive(Debug, Clone)]
pub struct CompiledMatcher {
    matcher: Matcher,
    regex: Option<Regex>,
}

impl CompiledMatcher {
    /// Whether a label value (empty when the label is absent) matches.
    pub fn matches_value(&self, value: &str) -> bool {
        match (self.matcher.op, &self.regex) {
            (MatchOp::Equal, _) => value == self.matcher.value,
            (MatchOp::NotEqual, _) => value != self.matcher.value,
            (MatchOp::Regex, Some(re)) => re.is_match(value),
            (MatchOp::NotRegex, Some(re)) => !re.is_match(value),
            (MatchOp::Regex | MatchOp::NotRegex, None) => false,
        }
    }

    /// Whether the label set matches.
    pub fn matches(&self, labels: &Labels) -> bool {
        let value = labels.get(&self.matcher.name).map_or("", String::as_str);
        self.matches_value(value)
    }
}
