//! `"mcp"` in blok.json: the server behind `POST /mcp` (BLOK-363). Whether it answers, what it
//! says of itself, and who may talk to it before any tool is asked.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::contract::{AuthMode, AuthPolicy};
use crate::ir::McpTrigger;

/// What an agent may know of a tool before it calls it: hints a client uses to decide when to ask
/// the person. Never a guard: `auth` and `access` are.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ToolAnnotations {
    /// It changes nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only_hint: Option<bool>,
    /// What it changes may be lost (a delete, an overwrite).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destructive_hint: Option<bool>,
    /// The same call twice does nothing more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotent_hint: Option<bool>,
    /// It reaches the outside world (the web, another service).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_world_hint: Option<bool>,
}

impl ToolAnnotations {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// On or off, or a `${env.NAME}` that says so (`true` or `1` is on).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum McpSwitch {
    Fixed(bool),
    Env(String),
}

/// blok.json `mcp`. Its texts may read `${env.NAME}`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct McpServerConfig {
    /// Absent, `/mcp` answers when a workflow is a tool. Off, it is a path like any other the app
    /// does not have (404).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<McpSwitch>,
    /// The server's name for clients (the project's when absent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Its name for people.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// What an agent should know before it uses any of the tools.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// Who may talk to the server at all: checked on every message, `initialize` and `tools/list`
    /// too. A tool without `auth` takes it, and one without `verify` signs in as it says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<Box<AuthPolicy>>,
    /// Where a client learns how to sign in (RFC 9728): a path of this app or a URL. A 401 names
    /// it in `WWW-Authenticate`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_metadata: Option<String>,
    /// Where a server of `servers` answers (`/admin/mcp`); the first one is on `/mcp`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// More servers, by the name a tool's `"server"` gives (BLOK-381): each lists its own tools and
    /// has its own `auth`, so an operator's tools are never shown to a customer's agent.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub servers: BTreeMap<String, Self>,
}

/// Where the app's first server answers.
pub const MCP_PATH: &str = "/mcp";

impl McpServerConfig {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Whether a refused caller gets the HTTP status the MCP authorization spec asks for (401,
    /// 403), and not a JSON-RPC error with status 200.
    pub fn refuses_by_status(&self) -> bool {
        self.auth.is_some() || self.resource_metadata.is_some()
    }

    /// Whether `/mcp` answers in an app with that many tools; [`Self::with_env`] first.
    pub fn answers(&self, tools: usize) -> bool {
        match &self.enabled {
            None => tools > 0,
            Some(McpSwitch::Fixed(on)) => *on,
            Some(McpSwitch::Env(text)) => is_on(text),
        }
    }

    /// This, with every `${env.NAME}` read from `env` (a name it does not have reads as nothing).
    #[must_use]
    pub fn with_env(mut self, env: &BTreeMap<String, String>) -> Self {
        let read = |text: &mut String| *text = fill(text, env);
        // On or off from here on: a value left as text would read as one blok.json may not hold.
        if let Some(McpSwitch::Env(text)) = &self.enabled {
            self.enabled = Some(McpSwitch::Fixed(is_on(&fill(text, env))));
        }
        self.texts().into_iter().for_each(read);
        self.resource_metadata = self.resource_metadata.filter(|url| !url.is_empty());
        self.servers = self
            .servers
            .into_iter()
            .map(|(name, server)| (name, server.with_env(env)))
            .collect();
        self
    }

    /// The path it answers on.
    pub fn path(&self) -> &str {
        self.path.as_deref().unwrap_or(MCP_PATH)
    }

    /// Every server of the app and its name; the one on `/mcp` has none.
    pub fn all(&self) -> impl Iterator<Item = (Option<&str>, &Self)> {
        let named = self.servers.iter();
        std::iter::once((None, self)).chain(named.map(|(name, s)| (Some(name.as_str()), s)))
    }

    /// The server that has a tool; an error when blok.json does not have the one it names, so an
    /// operator's tool never falls to the open server by a slip of the pen.
    pub fn server_of(&self, tool: &McpTrigger) -> Result<&Self, String> {
        let Some(name) = &tool.server else {
            return Ok(self);
        };
        self.servers.get(name).ok_or_else(|| {
            let known: Vec<&str> = self.servers.keys().map(String::as_str).collect();
            let known = match known.as_slice() {
                [] => "it has none".to_owned(),
                names => format!("it has {}", names.join(", ")),
            };
            format!("trigger.mcp names the server \"{name}\", which is not in blok.json mcp.servers ({known})")
        })
    }

    fn texts(&mut self) -> Vec<&mut String> {
        [
            &mut self.name,
            &mut self.title,
            &mut self.version,
            &mut self.instructions,
            &mut self.resource_metadata,
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    /// Gives a tool what its `auth` leaves out: all of it, or how a caller signs in. An error when
    /// it names a server the app does not have.
    pub fn lend_auth(&self, tool: &mut McpTrigger) -> Result<(), String> {
        let Some(server) = &self.server_of(tool)?.auth else {
            return Ok(());
        };
        let Some(own) = &mut tool.auth else {
            tool.auth = Some(server.as_ref().clone());
            return Ok(());
        };
        if own.mode != AuthMode::Public && own.verify.is_none() && own.header.is_none() {
            own.verify.clone_from(&server.verify);
            own.header.clone_from(&server.header);
        }
        Ok(())
    }

    /// What is wrong with it, `readable` telling which environment variables it may read.
    pub fn problems(&self, readable: impl Fn(&str) -> bool) -> Vec<String> {
        let mut out = self.own_problems(&readable);
        if self.path.is_some() {
            out.push("path is for a server of mcp.servers; the first one is on /mcp".to_owned());
        }
        let mut taken = BTreeMap::from([(MCP_PATH, "the first server")]);
        for (name, server) in &self.servers {
            let mut found = server.own_problems(&readable);
            if !server.servers.is_empty() {
                found.push("a named server has no servers of its own".to_owned());
            }
            match server.path.as_deref() {
                None => found.push("give the path it answers on (/admin/mcp)".to_owned()),
                Some(path) if !plain_path(path) => found.push(format!(
                    "path is \"{path}\". Give one with no parameters (/admin/mcp)"
                )),
                Some(path) => {
                    if let Some(other) = taken.insert(path, name) {
                        found.push(format!("path \"{path}\" is already {other}'s"));
                    }
                }
            }
            out.extend(
                found
                    .into_iter()
                    .map(|why| format!("servers.{name}: {why}")),
            );
        }
        out
    }

    fn own_problems(&self, readable: &impl Fn(&str) -> bool) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(McpSwitch::Env(text)) = &self.enabled
            && env_name(text).is_none()
        {
            out.push(format!(
                "enabled is \"{text}\". Write true, false or one \"${{env.NAME}}\""
            ));
        }
        let mut texts = self.clone();
        let switch = match &self.enabled {
            Some(McpSwitch::Env(text)) => Some(text.clone()),
            _ => None,
        };
        for text in texts.texts().into_iter().map(|t| &*t).chain(&switch) {
            for name in names(text) {
                match name.strip_prefix("env.") {
                    Some(var) if readable(var) => {}
                    Some(var) => out.push(format!(
                        "reads ${{env.{var}}}, which blok.json \"env\" does not list"
                    )),
                    None => out.push(format!("reads ${{{name}}}; it may read ${{env.NAME}} only")),
                }
            }
        }
        if let Some(at) = &self.resource_metadata
            && !(at.starts_with('/') || at.starts_with("http") || at.starts_with("${env."))
        {
            out.push(format!(
                "resourceMetadata is \"{at}\". Give a path of this app (/.well-known/oauth-protected-resource) or a URL"
            ));
        }
        if let Some(auth) = &self.auth {
            if auth.access.is_some() {
                out.push(
                    "auth.access checks one tool's caller. Name the rule in each tool's own auth"
                        .to_owned(),
                );
            }
            if auth.mode == AuthMode::Public {
                out.push("auth.mode is public, which lets everyone in. Leave auth out".to_owned());
            }
        }
        out
    }
}

/// Whether `path` is one fixed path of the app.
fn plain_path(path: &str) -> bool {
    path.len() > 1
        && path.starts_with('/')
        && !path.ends_with('/')
        && !path.contains(['{', '}', '*', ':', '$', '?', '#', ' '])
}

fn is_on(text: &str) -> bool {
    let text = text.trim();
    text == "1" || text.eq_ignore_ascii_case("true")
}

/// The variable a text that is one `${env.NAME}` and nothing else reads.
fn env_name(text: &str) -> Option<&str> {
    let name = text.trim().strip_prefix("${env.")?.strip_suffix('}')?;
    (!name.is_empty() && !name.contains(['$', '{', '}'])).then_some(name)
}

/// The names between `${` and `}`.
fn names(text: &str) -> Vec<&str> {
    text.split("${")
        .skip(1)
        .filter_map(|rest| rest.split_once('}'))
        .map(|(name, _)| name)
        .collect()
}

fn fill(text: &str, env: &BTreeMap<String, String>) -> String {
    let mut parts = text.split("${");
    let mut out = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        if let Some((name, rest)) = part.split_once('}') {
            let var = name.strip_prefix("env.").and_then(|name| env.get(name));
            out.push_str(var.map_or("", String::as_str));
            out.push_str(rest);
        } else {
            out.push_str("${");
            out.push_str(part);
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn config(raw: Value) -> McpServerConfig {
        serde_json::from_value(raw).unwrap()
    }

    fn env(on: &str) -> BTreeMap<String, String> {
        [("MCP_ON", on), ("ORIGIN", "https://app.example")]
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .into()
    }

    #[test]
    fn it_answers_when_there_is_a_tool_or_as_it_is_told() {
        let plain = McpServerConfig::default();
        assert!(plain.answers(1) && !plain.answers(0));
        assert!(!config(json!({ "enabled": false })).answers(3));
        assert!(config(json!({ "enabled": true })).answers(0));
        let by_env = config(json!({ "enabled": "${env.MCP_ON}" }));
        for (value, on) in [("true", true), ("1", true), ("false", false), ("", false)] {
            assert_eq!(
                by_env.clone().with_env(&env(value)).answers(3),
                on,
                "{value}"
            );
        }
        assert!(!by_env.with_env(&BTreeMap::new()).answers(3));
    }

    #[test]
    fn what_the_environment_filled_in_is_no_problem() {
        let by_env = config(json!({
            "enabled": "${env.MCP_ON}",
            "servers": { "admin": { "path": "/admin/mcp", "enabled": "${env.MCP_ON}" } }
        }));
        for vars in [env("true"), env("false"), env(""), BTreeMap::new()] {
            let read = by_env.clone().with_env(&vars);
            assert_eq!(read.problems(|_| true), Vec::<String>::new(), "{vars:?}");
        }
    }

    #[test]
    fn its_texts_read_the_environment() {
        let read = config(json!({
            "instructions": "Ask first. ${unclosed",
            "resourceMetadata": "${env.ORIGIN}/prm"
        }))
        .with_env(&env("1"));
        assert_eq!(read.resource_metadata.unwrap(), "https://app.example/prm");
        assert_eq!(read.instructions.unwrap(), "Ask first. ${unclosed");
    }

    #[test]
    fn a_tool_takes_what_its_auth_leaves_out() {
        let server = config(
            json!({ "auth": { "mode": "required", "verify": "keys/verify@1", "scopes": ["mcp"] } }),
        );
        let lend = |tool: Value| {
            let mut tool: McpTrigger = serde_json::from_value(tool).unwrap();
            server.lend_auth(&mut tool).unwrap();
            serde_json::to_value(tool.auth).unwrap()
        };
        assert_eq!(lend(json!({}))["scopes"], json!(["mcp"]));
        let own = lend(json!({ "auth": { "mode": "required", "access": "run" } }));
        assert_eq!(own["verify"], "keys/verify@1");
        assert_eq!(
            (&own["access"], &own["scopes"]),
            (&json!("run"), &Value::Null)
        );
        let other = lend(json!({ "auth": { "mode": "required", "verify": "pat/verify@1" } }));
        assert_eq!(other["verify"], "pat/verify@1");
        assert_eq!(
            lend(json!({ "auth": { "mode": "public" } }))["verify"],
            Value::Null
        );
    }

    #[test]
    fn a_tool_takes_the_auth_of_the_server_it_names() {
        let config = config(json!({
            "servers": { "admin": { "path": "/admin/mcp",
                "auth": { "mode": "required", "roles": ["operator"] }, "title": "${env.ORIGIN}" } }
        }));
        assert_eq!(config.problems(|_| true), Vec::<String>::new());
        let read = config.clone().with_env(&env("1"));
        let title = read.servers["admin"].title.clone();
        assert_eq!(title.unwrap(), "https://app.example");
        let lend = |tool: Value| {
            let mut tool: McpTrigger = serde_json::from_value(tool).unwrap();
            config.lend_auth(&mut tool).map(|()| tool.auth)
        };
        let auth = lend(json!({ "server": "admin" })).unwrap().unwrap();
        assert_eq!(auth.roles, ["operator"]);
        assert_eq!(lend(json!({})).unwrap(), None);
        let why = lend(json!({ "server": "adm" })).unwrap_err();
        assert!(why.contains("\"adm\"") && why.contains("admin"), "{why}");
    }

    #[test]
    fn a_named_server_needs_a_path_of_its_own() {
        let said = config(json!({ "path": "/x", "servers": {
            "a": {}, "b": { "path": "/mcp" }, "c": { "path": "/c/:id" },
            "d": { "path": "/d", "servers": { "e": { "path": "/e" } } }, "f": { "path": "/d" }
        } }))
        .problems(|_| true);
        assert_eq!(said.len(), 6, "{said:?}");
    }

    #[test]
    fn what_cannot_work_is_a_problem() {
        let said = config(json!({
            "enabled": "yes",
            "instructions": "${env.SECRET} ${request.body.x}",
            "resourceMetadata": "well-known",
            "auth": { "mode": "public", "access": "run" }
        }))
        .problems(|name| name == "MCP_ON");
        assert_eq!(said.len(), 6, "{said:?}");
        let fine =
            config(json!({ "enabled": "${env.MCP_ON}", "resourceMetadata": "/.well-known/x" }));
        assert_eq!(fine.problems(|name| name == "MCP_ON"), Vec::<String>::new());
    }
}
