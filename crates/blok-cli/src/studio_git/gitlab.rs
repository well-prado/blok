//! GitLab, gitlab.com or a server of one's own: its merge requests, rules and pipelines (REST v4).

use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::BlokError;
use reqwest::{Method, Url};
use serde_json::{Value, json};

use super::Where;
use super::elsewhere::Site;
use super::host::{Pull, Tests};
use super::web::{Web, under_parts};

pub(super) struct GitLab(pub Arc<Where>);

fn pull_of(one: &Value) -> Option<Pull> {
    // One from a fork is not of Studio's branch.
    let own = one["source_project_id"] == one["target_project_id"];
    let text = |key: &str| one[key].as_str().unwrap_or_default().to_owned();
    own.then_some(Pull {
        number: one["iid"].as_u64()?,
        url: text("web_url"),
        title: text("title"),
        head: text("sha"),
    })
}

/// How a job, or what another service says, counts.
fn state_of(one: &Value) -> &'static str {
    match one["status"].as_str().unwrap_or_default() {
        "success" | "skipped" | "manual" => "passed",
        "failed" if one["allow_failure"] == true => "passed",
        "failed" | "canceled" => "failed",
        _ => "running",
    }
}

impl GitLab {
    /// The project's name is one part of the address, whatever groups it is in.
    fn url(&self, path: &[&str], query: &[(&str, &str)]) -> Result<Url, BlokError> {
        let mut all = vec!["api", "v4", "projects", &self.0.repository];
        all.extend(path);
        under_parts(&self.0.url, &all, query)
    }
}

#[async_trait]
impl Site for GitLab {
    async fn protected(&self, web: &Web, branch: &str) -> Result<bool, BlokError> {
        let url = self.url(&["repository", "branches", branch], &[])?;
        let found = web.maybe(url).await?;
        Ok(found.is_none_or(|found| found["protected"] != false))
    }

    async fn pulls(&self, web: &Web, open: bool) -> Result<Vec<Pull>, BlokError> {
        let query = [
            ("state", if open { "opened" } else { "merged" }),
            ("source_branch", self.0.branch.as_str()),
            ("target_branch", self.0.base.as_str()),
            ("order_by", "updated_at"),
            ("per_page", "10"),
        ];
        let url = self.url(&["merge_requests"], &query)?;
        let list = web.get(url, "list the merge requests").await?;
        Ok(list
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(pull_of)
            .collect())
    }

    async fn joins(&self, web: &Web, pull: &Pull) -> Result<Option<bool>, BlokError> {
        let number = pull.number.to_string();
        let url = self.url(&["merge_requests", &number], &[])?;
        let one = web.get(url, "read a merge request").await?;
        let looking = [
            "checking",
            "unchecked",
            "preparing",
            "cannot_be_merged_recheck",
        ];
        let looks = [&one["detailed_merge_status"], &one["merge_status"]];
        let looks = looks.iter().filter_map(|status| status.as_str());
        if looks.into_iter().any(|status| looking.contains(&status)) {
            return Ok(None);
        }
        Ok(one["has_conflicts"].as_bool().map(|conflicts| !conflicts))
    }

    async fn open_pull(&self, web: &Web, title: &str, body: &str) -> Result<Pull, BlokError> {
        let new = json!({ "source_branch": self.0.branch, "target_branch": self.0.base,
            "title": title, "description": body });
        let url = self.url(&["merge_requests"], &[])?;
        let made = web
            .write(Method::POST, url, &new, "open the merge request")
            .await?;
        pull_of(&made).ok_or_else(|| web.strange("a merge request"))
    }

    async fn close_pull(&self, web: &Web, pull: &Pull) -> Result<(), BlokError> {
        let number = pull.number.to_string();
        let url = self.url(&["merge_requests", &number], &[])?;
        let close = json!({ "state_event": "close" });
        web.write(Method::PUT, url, &close, "close the merge request")
            .await?;
        Ok(())
    }

    async fn tests(&self, web: &Web, commit: &str) -> Result<Tests, BlokError> {
        let path = ["repository", "commits", commit, "statuses"];
        let said = web.maybe(self.url(&path, &[("per_page", "100")])?).await?;
        let mut tests = Tests {
            hidden: said.is_none(),
            ..Tests::default()
        };
        for one in said.iter().filter_map(Value::as_array).flatten() {
            tests.add(&one["name"], state_of(one), &one["target_url"]);
        }
        Ok(tests)
    }
}
