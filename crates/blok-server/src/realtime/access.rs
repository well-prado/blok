//! Who may use a channel (BLOK-233): `user:` and `tenant:` channels are their owner's, and blok.json
//! `"realtime": { "authorize": { "<prefix>": "<node id>" } }` lets a node of the app decide the rest.
//! What a live route listens to is the app's own until such a rule opens it (ADR 0064).

use std::collections::BTreeMap;
use std::sync::Arc;

use blok_domain::{BlokError, ErrorCategory, Principal};
use blok_engine::Engine;
use futures::{StreamExt as _, stream};
use serde::Deserialize;
use serde_json::{Value, json};

use super::ChannelSummary;

/// Channels asked about at once for one `GET /channels`.
const LIST_CONCURRENCY: usize = 8;

/// Who is on the other end: the signed-in principal, or an anonymous name.
#[derive(Debug, Clone)]
pub(super) struct Caller {
    pub subject: String,
    pub principal: Option<Principal>,
    pub operator: bool,
}

/// What a caller may do in a channel. `read` joins it, reads its presence and lists it; `write`
/// publishes to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub(super) struct Access {
    pub read: bool,
    pub write: bool,
}

impl Access {
    const ALL: Self = Self {
        read: true,
        write: true,
    };
    const NONE: Self = Self {
        read: false,
        write: false,
    };
}

/// The rule could not answer (a crash, a timeout, a database that does not answer): nobody gets in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Unavailable;

/// The app's channel rules: a node per channel prefix, the longest prefix that fits deciding. Any
/// other channel is open to every caller the realtime routes let in, except one a live route
/// listens to: the route decides who sees what changed, so its channels are the app's own.
#[derive(Clone)]
pub struct ChannelRules {
    engine: Arc<Engine>,
    nodes: BTreeMap<String, String>,
    /// The channels of the app's live routes (`run:${request.params.id}`).
    live: Vec<String>,
}

impl std::fmt::Debug for ChannelRules {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChannelRules")
            .field("nodes", &self.nodes)
            .finish_non_exhaustive()
    }
}

impl ChannelRules {
    /// `nodes` maps a channel prefix to the id of the node that decides.
    pub const fn new(engine: Arc<Engine>, nodes: BTreeMap<String, String>) -> Self {
        Self {
            engine,
            nodes,
            live: Vec::new(),
        }
    }

    /// Keeps the channels `live` routes listen to (their `live.on` templates) for the app itself,
    /// where no rule says otherwise.
    #[must_use]
    pub fn keeping(mut self, live: Vec<String>) -> Self {
        self.live = live;
        self
    }

    /// Whether a live route listens to `channel`: the text before its template's first `${`
    /// begins the name.
    fn is_live(&self, channel: &str) -> bool {
        self.live.iter().any(|name| match name.split_once("${") {
            Some((prefix, _)) => channel.starts_with(prefix),
            None => channel == name,
        })
    }

    fn node_for(&self, channel: &str) -> Option<&str> {
        self.nodes
            .iter()
            .filter(|(prefix, _)| channel.starts_with(prefix.as_str()))
            .max_by_key(|(prefix, _)| prefix.len())
            .map(|(_, node)| node.as_str())
    }

    /// What `caller` may do in `channel`. An operator (`blok:studio`) may do everything; a rule
    /// narrows a `user:` or `tenant:` channel, never opens it to others.
    pub(super) async fn access(
        &self,
        caller: &Caller,
        channel: &str,
    ) -> Result<Access, Unavailable> {
        if caller.operator {
            return Ok(Access::ALL);
        }
        if !owns(caller, channel) {
            return Ok(Access::NONE);
        }
        let Some(node) = self.node_for(channel) else {
            let kept = !has_owner(channel) && self.is_live(channel);
            return Ok(if kept { Access::NONE } else { Access::ALL });
        };
        let input = json!({ "channel": channel, "caller": caller_json(caller) });
        let why = match self.engine.call_guard(node, input).await {
            Ok(output) => match serde_json::from_value::<Access>(output) {
                Ok(access) => return Ok(access),
                Err(_) => "returned no { read, write }".to_owned(),
            },
            Err(err) if refuses(&err) => return Ok(Access::NONE),
            Err(err) => format!("failed: {}", err.code),
        };
        let log = self.engine.logger();
        log.error(&format!("realtime.authorize {node} {why}"));
        Err(Unavailable)
    }

    /// The channels `caller` may read, in order.
    pub(super) async fn readable(
        &self,
        caller: &Caller,
        channels: Vec<ChannelSummary>,
    ) -> Result<Vec<ChannelSummary>, Unavailable> {
        let mut answers = stream::iter(channels)
            .map(|summary| async move {
                let access = self.access(caller, &summary.channel).await?;
                Ok(access.read.then_some(summary))
            })
            .buffered(LIST_CONCURRENCY);
        let mut kept = Vec::new();
        while let Some(answer) = answers.next().await {
            kept.extend(answer?);
        }
        Ok(kept)
    }
}

/// Whether the name alone says whose the channel is.
fn has_owner(channel: &str) -> bool {
    channel.starts_with("user:") || channel.starts_with("tenant:")
}

/// `user:<subject>[:...]` is that user's alone and `tenant:<id>[:...]` that tenant's members'
/// alone; any other name has no owner.
fn owns(caller: &Caller, channel: &str) -> bool {
    let owner = |prefix: &str| {
        channel
            .strip_prefix(prefix)
            .map(|rest| rest.split(':').next().unwrap_or_default())
    };
    let who = caller.principal.as_ref();
    if let Some(user) = owner("user:") {
        return !user.is_empty() && who.is_some_and(|p| p.subject == user);
    }
    if let Some(tenant) = owner("tenant:") {
        return !tenant.is_empty() && who.is_some_and(|p| p.tenant_id.as_deref() == Some(tenant));
    }
    true
}

/// What the node reads of the caller; null when nobody is signed in.
fn caller_json(caller: &Caller) -> Value {
    let Some(who) = &caller.principal else {
        return Value::Null;
    };
    let mut out = json!({ "subject": who.subject, "roles": who.roles, "scopes": who.scopes });
    if let Some(tenant) = &who.tenant_id {
        out["tenantId"] = json!(tenant);
    }
    out
}

/// An error about this caller or channel (one the node declares, or an input it does not take, as
/// an anonymous caller's null), not about the check itself.
pub(super) const fn refuses(err: &BlokError) -> bool {
    !err.retryable
        && matches!(
            err.category,
            ErrorCategory::Data
                | ErrorCategory::Validation
                | ErrorCategory::Permission
                | ErrorCategory::NotFound
                | ErrorCategory::Conflict
        )
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use blok_engine::EngineBuilder;

    use super::*;

    #[tokio::test]
    async fn a_live_routes_channels_are_the_apps_own() {
        let (engine, _) = EngineBuilder::new().build().unwrap();
        let live = ["run:${request.params.id}", "orders", "user:${auth.subject}"];
        let rules = ChannelRules::new(Arc::new(engine), BTreeMap::new())
            .keeping(live.map(ToOwned::to_owned).to_vec());
        let ana = Caller {
            subject: "ana".to_owned(),
            principal: serde_json::from_value(json!({ "subject": "ana" })).ok(),
            operator: false,
        };
        for (channel, access) in [
            ("run:1", Access::NONE),
            ("orders", Access::NONE),
            ("orders:1", Access::ALL),
            ("runs:1", Access::ALL),
            ("user:ana", Access::ALL),
            ("user:bob", Access::NONE),
        ] {
            assert_eq!(rules.access(&ana, channel).await, Ok(access), "{channel}");
        }
        let operator = Caller {
            operator: true,
            ..ana
        };
        assert_eq!(rules.access(&operator, "run:1").await, Ok(Access::ALL));
    }
}
