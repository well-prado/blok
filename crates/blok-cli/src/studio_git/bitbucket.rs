//! Bitbucket Cloud: its pull requests, rules and builds (REST 2.0).

use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::BlokError;
use reqwest::{Method, Url};
use serde_json::{Value, json};

use super::Where;
use super::elsewhere::Site;
use super::host::{Pull, Tests};
use super::web::{Web, under};

pub(super) const SITE: &str = "https://bitbucket.org";
const API: &str = "https://api.bitbucket.org/2.0";

pub(super) struct Bitbucket(pub Arc<Where>);

fn pull_of(one: &Value) -> Option<Pull> {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    Some(Pull {
        number: one["id"].as_u64()?,
        url: text(&one["links"]["html"]["href"]),
        title: text(&one["title"]),
        head: text(&one["source"]["commit"]["hash"]),
    })
}

/// How a build of either Bitbucket counts.
pub(super) fn state_of(build: &Value) -> &'static str {
    match build["state"].as_str().unwrap_or_default() {
        "SUCCESSFUL" => "passed",
        "FAILED" | "STOPPED" | "CANCELLED" => "failed",
        _ => "running",
    }
}

pub(super) fn builds(said: Option<&Value>) -> Tests {
    let mut tests = Tests {
        hidden: said.is_none(),
        ..Tests::default()
    };
    let list = said.and_then(|said| said["values"].as_array());
    for build in list.into_iter().flatten() {
        let name = [&build["name"], &build["key"]];
        let name = name.into_iter().find(|name| name.is_string());
        tests.add(name.unwrap_or(&Value::Null), state_of(build), &build["url"]);
    }
    tests
}

/// Whether the pattern of a rule, where `*` is anything, takes `name`.
pub(super) fn takes(pattern: &str, name: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or_default();
    let Some(mut left) = name.strip_prefix(first) else {
        return false;
    };
    let Some(last) = parts.next_back() else {
        return left.is_empty();
    };
    for part in parts {
        let Some(at) = left.find(part) else {
            return false;
        };
        left = &left[at + part.len()..];
    }
    left.ends_with(last)
}

impl Bitbucket {
    fn url(&self, path: &str, query: &[(&str, &str)]) -> Result<Url, BlokError> {
        let there = format!("{}/2.0", self.0.url);
        let api = if self.0.url == SITE { API } else { &there };
        let path = format!("repositories/{}/{path}", self.0.repository);
        under(api, &path, query)
    }
}

#[async_trait]
impl Site for Bitbucket {
    async fn protected(&self, web: &Web, branch: &str) -> Result<bool, BlokError> {
        let query = [("kind", "push"), ("pagelen", "100")];
        let rules = web.maybe(self.url("branch-restrictions", &query)?).await?;
        let Some(rules) = rules.as_ref().and_then(|rules| rules["values"].as_array()) else {
            return Ok(true);
        };
        // A rule of the branching model names no branch: it may be this one.
        let of = |rule: &Value| match rule["pattern"].as_str().filter(|one| !one.is_empty()) {
            Some(pattern) => takes(pattern, branch),
            None => true,
        };
        Ok(rules.iter().any(of))
    }

    async fn pulls(&self, web: &Web, open: bool) -> Result<Vec<Pull>, BlokError> {
        let state = if open { "OPEN" } else { "MERGED" };
        let which = format!(
            "source.branch.name=\"{}\" AND destination.branch.name=\"{}\" AND state=\"{state}\"",
            self.0.branch, self.0.base
        );
        let query = [
            ("q", which.as_str()),
            ("sort", "-updated_on"),
            ("pagelen", "10"),
        ];
        let list = web
            .get(self.url("pullrequests", &query)?, "list the pull requests")
            .await?;
        // One from a fork is not of Studio's branch.
        let own = |one: &&Value| {
            let of = one["source"]["repository"]["full_name"].as_str();
            of.is_some_and(|of| of.eq_ignore_ascii_case(&self.0.repository))
        };
        let list = list["values"].as_array().into_iter().flatten().filter(own);
        Ok(list.filter_map(pull_of).collect())
    }

    /// It cannot always tell, and says so with an error too.
    async fn joins(&self, web: &Web, pull: &Pull) -> Result<Option<bool>, BlokError> {
        let path = format!("pullrequests/{}/mergeability/checks", pull.number);
        let said = web.maybe(self.url(&path, &[])?).await.ok().flatten();
        let checks = said.as_ref().and_then(|said| said["values"].as_array());
        let of_git = |check: &&Value| check["type"] == "git_mergeability_check";
        let check = checks.and_then(|checks| checks.iter().find(of_git));
        Ok(check.and_then(|check| match check["reason"].as_str() {
            Some("clean") => Some(true),
            Some("conflicts") => Some(false),
            _ => None,
        }))
    }

    async fn open_pull(&self, web: &Web, title: &str, body: &str) -> Result<Pull, BlokError> {
        let new = json!({ "title": title, "description": body,
            "source": { "branch": { "name": self.0.branch } },
            "destination": { "branch": { "name": self.0.base } } });
        let url = self.url("pullrequests", &[])?;
        let made = web
            .write(Method::POST, url, &new, "open the pull request")
            .await?;
        pull_of(&made).ok_or_else(|| web.strange("a pull request"))
    }

    async fn close_pull(&self, web: &Web, pull: &Pull) -> Result<(), BlokError> {
        let url = self.url(&format!("pullrequests/{}/decline", pull.number), &[])?;
        web.write(Method::POST, url, &json!({}), "close the pull request")
            .await?;
        Ok(())
    }

    async fn tests(&self, web: &Web, commit: &str) -> Result<Tests, BlokError> {
        let url = self.url(&format!("commit/{commit}/statuses"), &[("pagelen", "100")])?;
        Ok(builds(web.maybe(url).await?.as_ref()))
    }
}

#[cfg(test)]
mod tests {
    use super::takes;

    #[test]
    fn a_rule_takes_the_branches_of_its_pattern() {
        for (pattern, name, is) in [
            ("main", "main", true),
            ("main", "maintenance", false),
            ("*", "main", true),
            ("**", "release/1", true),
            ("release/*", "release/1", true),
            ("release/*", "main", false),
            ("*/fix", "a/fix", true),
            ("a*b*c", "a1b2c", true),
            ("a*b*c", "a1c2b", false),
            ("ab*ba", "aba", false),
        ] {
            assert_eq!(takes(pattern, name), is, "{pattern} {name}");
        }
    }
}
