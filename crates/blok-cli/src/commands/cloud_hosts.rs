//! `blokctl cloud hosts add|ls|drain|reboot|rm` and `blokctl cloud scale`: the `hosts` provider of BLOK
//! Cloud (well-prado/blok-cloud `docs/hosts.md`), where apps run on VMs and machines you own.
//!
//! The control plane does the work: `POST /v1/hosts` pins the host key, installs Podman,
//! `WireGuard`, nftables, Caddy and a pinned `blokctl` over SSH from frozen templates, and starts
//! `blokctl agent` with a one-time enrollment token. The CLI only sends the request: the SSH
//! private key goes in the body (the control plane hands it to a short-lived `ssh-agent`, never
//! argv or a file) and is never printed. With `--no-ssh` no key is sent, and the answer's
//! `install_command` is printed for its owner to run on the machine (CLOUD-438).

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use blok_domain::BlokError;
use serde_json::{Value, json};

use super::cloud_api::{Api, cloud_error};
use crate::project::cli_io;

/// The roles a host can have. `sandbox` goes with no other: the control plane refuses it otherwise.
pub const ROLES: [&str; 4] = ["edge", "worker", "builder", "sandbox"];
/// What a host does unless told otherwise.
const DEFAULT_ROLES: [&str; 3] = ["edge", "worker", "builder"];

/// `blokctl cloud hosts add`.
#[derive(Debug, Clone)]
pub struct HostAdd {
    pub name: String,
    pub address: String,
    pub ssh_user: String,
    pub ssh_port: u16,
    pub ssh_key: Option<PathBuf>,
    pub no_ssh: bool,
    pub roles: Vec<String>,
    pub team: Option<String>,
}

/// Reads an SSH private key; refuses a public key, which would only fail later on the host.
pub fn read_private_key(path: &Path) -> Result<String, BlokError> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| cli_io(&format!("read {}", path.display()), &e))?;
    if !text.contains("PRIVATE KEY-----") {
        return Err(
            cloud_error(format!("{} is not an SSH private key", path.display())).with_remediation(
                "pass the private key file (e.g. ~/.ssh/id_ed25519), not the .pub",
            ),
        );
    }
    Ok(text)
}

/// `--ssh-key`, else `~/.ssh/id_ed25519` when it exists; `None` lets the control plane use the
/// key it already holds for the team.
fn ssh_key_text(explicit: Option<&Path>) -> Result<Option<String>, BlokError> {
    if let Some(path) = explicit {
        return read_private_key(path).map(Some);
    }
    let default = std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".ssh/id_ed25519"));
    match default.filter(|p| p.is_file()) {
        Some(path) => read_private_key(&path).map(Some),
        None => Ok(None),
    }
}

/// The roles, checked; none means the usual three.
pub fn roles(list: &[String]) -> Result<Vec<String>, BlokError> {
    if list.is_empty() {
        return Ok(DEFAULT_ROLES.iter().map(|r| (*r).to_owned()).collect());
    }
    let mut out: Vec<String> = Vec::new();
    for role in list.iter().map(|r| r.trim().to_ascii_lowercase()) {
        if !ROLES.contains(&role.as_str()) {
            return Err(
                cloud_error(format!("unknown host role {role:?}")).with_remediation(
                    "roles are edge, worker and builder (comma separated), or sandbox alone",
                ),
            );
        }
        if !out.contains(&role) {
            out.push(role);
        }
    }
    Ok(out)
}

/// The body of `POST /v1/hosts`.
pub fn host_body(opts: &HostAdd, ssh_key: Option<&str>) -> Result<Value, BlokError> {
    if opts.address.trim().is_empty() || opts.name.trim().is_empty() {
        return Err(cloud_error("a host needs a name and an --address"));
    }
    Ok(json!({
        "name": opts.name,
        "address": opts.address,
        "ssh_user": opts.ssh_user,
        "ssh_port": opts.ssh_port,
        "ssh_key": ssh_key,
        "roles": roles(&opts.roles)?,
        "team_id": opts.team,
    }))
}

/// Creates the host: `{ "host": {..}, "enroll_token", "install_command", .. }`.
async fn create_host(api: &mut Api, opts: &HostAdd) -> Result<Value, BlokError> {
    let key = if opts.no_ssh {
        None
    } else {
        ssh_key_text(opts.ssh_key.as_deref())?
    };
    let body = host_body(opts, key.as_deref())?;
    api.post("/v1/hosts", &body, "add the host").await
}

/// Creates the host; the answer is the host as the control plane has it (`state: bootstrapping`).
pub async fn add_host(api: &mut Api, opts: &HostAdd) -> Result<Value, BlokError> {
    Ok(create_host(api, opts).await?["host"].take())
}

/// What `hosts add` prints. A host sent without a key waits for its owner to run the command; an
/// older control plane answers only the token, for `blokctl agent enroll`.
pub fn added(answer: &Value) -> String {
    let host = &answer["host"];
    let (name, id, state) = (text(host, "name"), text(host, "id"), text(host, "state"));
    let next = if let Some(command) = answer["install_command"].as_str() {
        format!("run this on the machine within 30 minutes (it works once):\n\n  {command}\n\n")
    } else if let Some(token) = answer["enroll_token"].as_str() {
        format!(
            "this control plane has no install command. With blokctl on the machine, give this token\n\
             on stdin to `blokctl agent enroll` within 30 minutes: {token}\n"
        )
    } else {
        "the control plane installs it over SSH now.\n".to_owned()
    };
    format!("Added host {name} ({id}), {state}: {next}Follow it with: blokctl cloud hosts ls\n")
}

/// The hosts list, from either `[..]` or `{ "hosts": [..] }`.
pub fn host_list(answer: &Value) -> Vec<Value> {
    answer
        .as_array()
        .or_else(|| answer["hosts"].as_array())
        .cloned()
        .unwrap_or_default()
}

fn text(v: &Value, key: &str) -> String {
    match &v[key] {
        Value::String(s) => s.clone(),
        Value::Null => "-".to_owned(),
        Value::Array(items) => items
            .iter()
            .map(|i| i.as_str().map_or_else(|| i.to_string(), str::to_owned))
            .collect::<Vec<_>>()
            .join(","),
        other => other.to_string(),
    }
}

/// The state, and what it says of a reboot: one under way, asked for or due.
fn state_of(host: &Value) -> String {
    let state = text(host, "state");
    match host["reboot"]["state"].as_str() {
        Some("waiting") => format!("{state}, reboots next"),
        Some("rebooting") => "rebooting".to_owned(),
        Some(_) => format!("{state} to reboot"),
        None if waits_for_reboot(host) => format!("{state}, needs reboot"),
        None => state,
    }
}

fn waits_for_reboot(host: &Value) -> bool {
    host["reboot"]["required"].as_bool() == Some(true) && host["reboot"]["state"].is_null()
}

/// One line per host: id, name, address, state, roles.
pub fn hosts_table(hosts: &[Value]) -> String {
    if hosts.is_empty() {
        return "No hosts yet. Add one: blokctl cloud hosts add <name> --address <ip>\n".to_owned();
    }
    let mut out = format!(
        "{:<16} {:<16} {:<20} {:<21} ROLES\n",
        "ID", "NAME", "ADDRESS", "STATE"
    );
    for h in hosts {
        let _ = writeln!(
            out,
            "{:<16} {:<16} {:<20} {:<21} {}",
            text(h, "id"),
            text(h, "name"),
            text(h, "address"),
            state_of(h),
            text(h, "roles")
        );
    }
    out
}

fn pretty(v: &Value) -> String {
    format!("{}\n", serde_json::to_string_pretty(v).unwrap_or_default())
}

/// `blokctl cloud hosts add`.
pub async fn cmd_hosts_add(opts: &HostAdd, as_json: bool) -> Result<String, BlokError> {
    let mut api = Api::signed_in().await?;
    let mut answer = create_host(&mut api, opts).await?;
    if as_json {
        // The host alone, as ever; without SSH also what its owner must run.
        return Ok(pretty(&if opts.no_ssh {
            answer
        } else {
            answer["host"].take()
        }));
    }
    Ok(added(&answer))
}

/// `blokctl cloud hosts ls`.
pub async fn cmd_hosts_list(as_json: bool) -> Result<String, BlokError> {
    let mut api = Api::signed_in().await?;
    let answer = api.get("/v1/hosts", "list the hosts").await?;
    if as_json {
        return Ok(pretty(&json!(host_list(&answer))));
    }
    Ok(hosts_table(&host_list(&answer)))
}

/// `blokctl cloud hosts drain <id>`: no new instance lands there and its instances move away.
pub async fn cmd_hosts_drain(id: &str, as_json: bool) -> Result<String, BlokError> {
    let mut api = Api::signed_in().await?;
    let answer = drain_host(&mut api, id).await?;
    if as_json {
        return Ok(pretty(&answer));
    }
    Ok(format!(
        "Draining host {id}: its instances move to other hosts.\n"
    ))
}

pub async fn drain_host(api: &mut Api, id: &str) -> Result<Value, BlokError> {
    api.post(
        &format!("/v1/hosts/{}/drain", segment(id)?),
        &json!({}),
        "drain the host",
    )
    .await
}

/// What `hosts reboot` asks.
#[derive(Debug, Clone, Copy)]
pub enum Reboot {
    Ask { allow_downtime: bool },
    Cancel,
}

/// The hosts to ask: the one named, or every ready one that waits for a reboot.
async fn to_reboot(api: &mut Api, id: Option<&str>) -> Result<Vec<String>, BlokError> {
    if let Some(id) = id {
        return Ok(vec![id.to_owned()]);
    }
    let answer = api.get("/v1/hosts", "list the hosts").await?;
    Ok(host_list(&answer)
        .iter()
        .filter(|h| h["state"] == "ready" && waits_for_reboot(h))
        .map(|h| text(h, "id"))
        .collect())
}

pub async fn reboot_host(api: &mut Api, id: &str, ask: Reboot) -> Result<Value, BlokError> {
    let path = format!("/v1/hosts/{}/reboot", segment(id)?);
    match ask {
        Reboot::Ask { allow_downtime } => {
            let body = json!({ "allow_downtime": allow_downtime });
            api.post(&path, &body, "reboot the host").await
        }
        Reboot::Cancel => api.delete(&path, "call off the reboot").await,
    }
}

/// `blokctl cloud hosts reboot <id> | --waiting`: the control plane reboots a team's hosts one at a time.
pub async fn cmd_hosts_reboot(
    id: Option<&str>,
    ask: Reboot,
    as_json: bool,
) -> Result<String, BlokError> {
    let mut api = Api::signed_in().await?;
    let ids = to_reboot(&mut api, id).await?;
    let mut hosts = Vec::new();
    for id in &ids {
        hosts.push(reboot_host(&mut api, id, ask).await?["host"].take());
    }
    if as_json {
        return Ok(pretty(&json!({ "hosts": hosts })));
    }
    Ok(match ask {
        _ if ids.is_empty() => "No ready host waits for a reboot.\n".to_owned(),
        Reboot::Cancel => format!("Called off the reboot of {}.\n", ids.join(", ")),
        Reboot::Ask { .. } => format!(
            "Will reboot {}: one at a time, its instances moved away first.\n\
             Follow it with: blokctl cloud hosts ls\n",
            ids.join(", ")
        ),
    })
}

/// `blokctl cloud hosts rm <id>`: revokes its agent token and forgets it.
pub async fn cmd_hosts_remove(id: &str, as_json: bool) -> Result<String, BlokError> {
    let mut api = Api::signed_in().await?;
    let answer = remove_host(&mut api, id).await?;
    if as_json {
        return Ok(pretty(&answer));
    }
    Ok(format!("Removed host {id}.\n"))
}

pub async fn remove_host(api: &mut Api, id: &str) -> Result<Value, BlokError> {
    api.delete(&format!("/v1/hosts/{}", segment(id)?), "remove the host")
        .await
}

/// An id or name as one URL path segment: no `/`, `?`, `#`, `%` or space can change the route.
pub fn segment(id: &str) -> Result<&str, BlokError> {
    let ok = |c: char| c.is_ascii_alphanumeric() || "_.-".contains(c);
    if !id.is_empty() && id.chars().all(ok) {
        return Ok(id);
    }
    Err(cloud_error(format!("{id:?} is not an id")))
}

/// `blokctl cloud scale`.
#[derive(Debug, Clone, Copy)]
pub struct Scale {
    pub min: u32,
    pub max: u32,
    pub target_inflight: Option<f64>,
}

/// The body of `PATCH /v1/host-apps/:app`.
pub fn scale_body(scale: &Scale) -> Result<Value, BlokError> {
    if scale.min > scale.max {
        return Err(cloud_error(format!(
            "--min {} is above --max {}",
            scale.min, scale.max
        )));
    }
    if scale.max == 0 {
        return Err(cloud_error("--max must be at least 1"));
    }
    if let Some(t) = scale.target_inflight
        && !(t.is_finite() && t > 0.0)
    {
        return Err(cloud_error("--target-inflight must be above 0"));
    }
    Ok(json!({
        "instances_min": scale.min,
        "instances_max": scale.max,
        "target_inflight": scale.target_inflight,
    }))
}

pub async fn scale_app(api: &mut Api, app: &str, scale: &Scale) -> Result<Value, BlokError> {
    let body = scale_body(scale)?;
    api.patch(
        &format!("/v1/host-apps/{}", segment(app)?),
        &body,
        "scale the app",
    )
    .await
}

/// `blokctl cloud scale <app> --min N --max M [--target-inflight X]`.
pub async fn cmd_scale(app: &str, scale: &Scale, as_json: bool) -> Result<String, BlokError> {
    let mut api = Api::signed_in().await?;
    let answer = scale_app(&mut api, app, scale).await?;
    if as_json {
        return Ok(pretty(&answer));
    }
    let target = scale.target_inflight.map_or_else(String::new, |t| {
        format!(", {t} requests in flight per instance")
    });
    Ok(format!(
        "{app} scales between {} and {} instances{target}.\n",
        scale.min, scale.max
    ))
}

#[cfg(test)]
pub(crate) mod tests;
