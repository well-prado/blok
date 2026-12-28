//! Bitbucket Data Center, a server of one's own: its pull requests, rules and builds (REST 1.0). A
//! repository is `KEY/slug`, a person's own `~name/slug`.

use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::BlokError;
use reqwest::{Method, Url};
use serde_json::{Value, json};

use super::Where;
use super::bitbucket::{builds, takes};
use super::elsewhere::Site;
use super::host::{Pull, Tests};
use super::web::{Web, under};

pub(super) struct BitbucketServer(pub Arc<Where>);

fn pull_of(one: &Value) -> Option<Pull> {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    Some(Pull {
        number: one["id"].as_u64()?,
        url: text(&one["links"]["self"][0]["href"]),
        title: text(&one["title"]),
        head: text(&one["fromRef"]["latestCommit"]),
    })
}

fn full(branch: &str) -> String {
    format!("refs/heads/{branch}")
}

/// Whether `rule` keeps changes to `branch` for pull requests.
fn stops(rule: &Value, branch: &str) -> bool {
    if !matches!(
        rule["type"].as_str(),
        Some("read-only" | "pull-request-only")
    ) {
        return false;
    }
    let matcher = &rule["matcher"];
    let name = matcher["id"].as_str().unwrap_or_default();
    match matcher["type"]["id"].as_str() {
        Some("BRANCH") => name == full(branch),
        Some("PATTERN") => takes(name, branch) || takes(name, &full(branch)),
        // One of the branching model may be this one.
        _ => true,
    }
}

impl BitbucketServer {
    fn url(&self, api: &str, path: &str, query: &[(&str, &str)]) -> Result<Url, BlokError> {
        let (key, slug) = self.0.repository.split_once('/').unwrap_or_default();
        let path = format!("rest/{api}/projects/{key}/repos/{slug}/{path}");
        under(&self.0.url, &path, query)
    }

    fn api(&self, path: &str, query: &[(&str, &str)]) -> Result<Url, BlokError> {
        self.url("api/1.0", path, query)
    }
}

#[async_trait]
impl Site for BitbucketServer {
    async fn protected(&self, web: &Web, branch: &str) -> Result<bool, BlokError> {
        let url = self.url(
            "branch-permissions/2.0",
            "restrictions",
            &[("limit", "500")],
        )?;
        let rules = web.maybe(url).await?;
        let Some(rules) = rules.as_ref().and_then(|rules| rules["values"].as_array()) else {
            return Ok(true);
        };
        Ok(rules.iter().any(|rule| stops(rule, branch)))
    }

    async fn pulls(&self, web: &Web, open: bool) -> Result<Vec<Pull>, BlokError> {
        let from = full(&self.0.branch);
        let query = [
            ("state", if open { "OPEN" } else { "MERGED" }),
            ("direction", "OUTGOING"),
            ("at", from.as_str()),
            ("order", "NEWEST"),
            ("limit", "25"),
        ];
        let list = web
            .get(self.api("pull-requests", &query)?, "list the pull requests")
            .await?;
        let own = |one: &&Value| {
            let (from, to) = (&one["fromRef"], &one["toRef"]);
            to["id"] == full(&self.0.base).as_str()
                && from["repository"]["id"] == to["repository"]["id"]
        };
        let list = list["values"].as_array().into_iter().flatten().filter(own);
        Ok(list.filter_map(pull_of).collect())
    }

    async fn joins(&self, web: &Web, pull: &Pull) -> Result<Option<bool>, BlokError> {
        let url = self.api(&format!("pull-requests/{}/merge", pull.number), &[])?;
        let said = web.maybe(url).await?;
        let conflicted = said.and_then(|said| said["conflicted"].as_bool());
        Ok(conflicted.map(|conflicted| !conflicted))
    }

    async fn open_pull(&self, web: &Web, title: &str, body: &str) -> Result<Pull, BlokError> {
        let (key, slug) = self.0.repository.split_once('/').unwrap_or_default();
        let at = |branch: &str| json!({ "id": full(branch), "repository": { "slug": slug, "project": { "key": key } } });
        let new = json!({ "title": title, "description": body,
            "fromRef": at(&self.0.branch), "toRef": at(&self.0.base) });
        let url = self.api("pull-requests", &[])?;
        let made = web
            .write(Method::POST, url, &new, "open the pull request")
            .await?;
        pull_of(&made).ok_or_else(|| web.strange("a pull request"))
    }

    async fn close_pull(&self, web: &Web, pull: &Pull) -> Result<(), BlokError> {
        let path = format!("pull-requests/{}", pull.number);
        let one = web
            .get(self.api(&path, &[])?, "read a pull request")
            .await?;
        // It takes the answer of who saw the last version alone.
        let version = one["version"].as_u64().unwrap_or_default().to_string();
        let url = self.api(&format!("{path}/decline"), &[("version", &version)])?;
        web.write(Method::POST, url, &json!({}), "close the pull request")
            .await?;
        Ok(())
    }

    async fn tests(&self, web: &Web, commit: &str) -> Result<Tests, BlokError> {
        let path = format!("rest/build-status/1.0/commits/{commit}");
        let url = under(&self.0.url, &path, &[("limit", "100")])?;
        Ok(builds(web.maybe(url).await?.as_ref()))
    }
}

#[cfg(test)]
mod tests {
    use super::stops;
    use serde_json::json;

    #[test]
    fn a_rule_that_only_forbids_rewriting_lets_a_change_in() {
        let rule = |kind: &str, at: &str, id: &str| json!({ "type": kind, "matcher": { "id": id, "type": { "id": at } } });
        for (rule, is) in [
            (rule("pull-request-only", "BRANCH", "refs/heads/main"), true),
            (rule("read-only", "BRANCH", "refs/heads/next"), false),
            (
                rule("fast-forward-only", "BRANCH", "refs/heads/main"),
                false,
            ),
            (rule("read-only", "PATTERN", "ma*"), true),
            (rule("read-only", "PATTERN", "release/*"), false),
            (
                rule("pull-request-only", "MODEL_BRANCH", "production"),
                true,
            ),
        ] {
            assert_eq!(stops(&rule, "main"), is, "{rule}");
        }
    }
}
