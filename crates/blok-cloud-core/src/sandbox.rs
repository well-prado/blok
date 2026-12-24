//! Sandboxes (BLOK Cloud ADR 0057): containers of someone else's image, on hosts that run nothing
//! else. The wire shapes of `/agent/v1/sandboxes*`, the `podman` arguments of one and the firewall
//! around all of them. Pure, like the rest of this crate.

use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::render::{RenderError, check, ident, path_or_ref};
use crate::types::OutputLine;

/// The network of the sandboxes: each has a `/30` of its own, told by its slot.
pub const SANDBOX_CIDR: &str = "10.92.0.0/16";
/// How many of those there are.
pub const SANDBOX_SLOTS: u16 = 16_384;
/// Where a sandbox reads its own metadata: this port of its gateway.
pub const METADATA_PORT: u16 = 9180;
/// The nftables table around the sandboxes; [`sandbox_nftables`] replaces it whole.
pub const SANDBOX_TABLE: &str = "blok_sandbox";
/// Processes and threads of one sandbox, gVisor's own included.
const PIDS: u32 = 2_048;
/// Public resolvers: the cloud's would answer on its metadata address, and names inside its network.
const DNS: [&str; 2] = ["1.1.1.1", "8.8.8.8"];
/// Everything that is not the public internet, and Azure's own host address.
const NOT_PUBLIC: &str = "0.0.0.0/8, 10.0.0.0/8, 100.64.0.0/10, 127.0.0.0/8, 168.63.129.16, \
     169.254.0.0/16, 172.16.0.0/12, 192.0.0.0/24, 192.0.2.0/24, 192.168.0.0/16, 198.18.0.0/15, \
     198.51.100.0/24, 203.0.113.0/24, 224.0.0.0/3";

/// `GET /agent/v1/sandboxes?after=<revision>`: every sandbox this host should know of.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SandboxList {
    pub revision: u64,
    pub sandboxes: Vec<SandboxSpec>,
}

/// One sandbox as the control plane wants it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SandboxSpec {
    pub id: String,
    pub image: String,
    /// Replaces the image's entrypoint and command.
    #[serde(default)]
    pub command: Option<Vec<String>>,
    pub cpu: f64,
    pub mem_mb: u64,
    pub disk_mb: u64,
    /// Running time, time frozen left out. Absent: no limit.
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    pub target: SandboxTarget,
    /// Goes up with every change of `target`; a report names the one it answers.
    pub epoch: u64,
    /// What the sandbox reads at `/env` of its metadata address.
    #[serde(default)]
    pub metadata: Map<String, Value>,
    /// Seconds between `SIGTERM` and `SIGKILL` once removed.
    #[serde(default = "default_grace")]
    pub grace_secs: u32,
}

const fn default_grace() -> u32 {
    10
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SandboxTarget {
    Running,
    Frozen,
    Removed,
}

/// Where a sandbox is on its host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SandboxState {
    Starting,
    Running,
    Frozen,
    /// Its first process ended by itself.
    Exited,
    /// It ended another way: see `reason`.
    Failed,
    /// Nothing is left of it here.
    Removed,
}

impl SandboxState {
    /// Whether it is over: it will never run again.
    pub const fn ended(self) -> bool {
        matches!(self, Self::Exited | Self::Failed | Self::Removed)
    }
}

/// Why a sandbox failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxReason {
    ImageNotFound,
    StartFailed,
    TimedOut,
    OutOfMemory,
    RestoreFailed,
    /// The host went down under it.
    HostLost,
}

/// `POST /agent/v1/sandboxes/reports` carries a list of these.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SandboxReport {
    pub id: String,
    pub epoch: u64,
    pub state: SandboxState,
    /// Whether any process of it ever ran.
    pub started: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<SandboxReason>,
    /// What went wrong, in words. On a `running` one: why its freeze did not happen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The last lines of its output, once it ended.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<OutputLine>,
    pub at: String,
}

/// `GET /agent/v1/sandboxes/:id/start`: what only its host may know, asked for once.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SandboxSecrets {
    #[serde(default)]
    pub env: std::collections::BTreeMap<String, String>,
    /// The login its image is pulled with; absent for a public one.
    #[serde(default)]
    pub registry: Option<RegistryLogin>,
}

impl std::fmt::Debug for SandboxSecrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SandboxSecrets").finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryLogin {
    pub username: String,
    pub password: String,
}

impl std::fmt::Debug for RegistryLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegistryLogin").finish_non_exhaustive()
    }
}

/// The bridge of `slot`, which the firewall tells sandboxes by.
pub fn sandbox_interface(slot: u16) -> String {
    format!("blksb{slot}")
}

fn slot_address(slot: u16, last: u16) -> String {
    let n = (slot % SANDBOX_SLOTS) * 4 + last;
    format!("10.92.{}.{}", n >> 8, n & 0xff)
}

pub fn sandbox_subnet(slot: u16) -> String {
    format!("{}/30", slot_address(slot, 0))
}

/// The host's side of the sandbox's network.
pub fn sandbox_gateway(slot: u16) -> String {
    slot_address(slot, 1)
}

/// The sandbox's address, as its requests come.
pub fn sandbox_address(slot: u16) -> String {
    slot_address(slot, 2)
}

pub fn metadata_url(slot: u16) -> String {
    format!("http://{}:{METADATA_PORT}", sandbox_gateway(slot))
}

/// Files of one sandbox on its host.
#[derive(Debug, Clone, Copy)]
pub struct SandboxFiles<'a> {
    /// The script Podman takes for its OCI runtime.
    pub runtime: &'a str,
    pub env_file: &'a str,
    pub log: &'a str,
}

/// The `podman` arguments that start a sandbox in the background: gVisor through `files.runtime`
/// (which also caps the disk), its own network and users, no capability, no swap. Podman never
/// starts it again by itself.
pub fn sandbox_args(
    spec: &SandboxSpec,
    files: &SandboxFiles<'_>,
) -> Result<Vec<String>, RenderError> {
    let id = check("sandbox id", &spec.id, ident)?;
    if !(spec.cpu.is_finite() && spec.cpu > 0.0) || spec.mem_mb == 0 || spec.disk_mb == 0 {
        return Err(RenderError {
            what: "sandbox limits",
            value: format!(
                "cpu {} memMb {} diskMb {}",
                spec.cpu, spec.mem_mb, spec.disk_mb
            ),
        });
    }
    if spec.image.starts_with('-') {
        return Err(RenderError {
            what: "sandbox image",
            value: spec.image.clone(),
        });
    }
    let path = |what, value| check(what, value, path_or_ref);
    let mut out: Vec<String> = ["run", "--detach", "--quiet", "--pull=never", "--restart=no"]
        .map(str::to_owned)
        .to_vec();
    out.extend([
        format!("--name={id}"),
        format!("--network={id}"),
        format!("--label=blok.sandbox={id}"),
        format!("--runtime={}", path("sandbox runtime", files.runtime)?),
        format!("--env-file={}", path("env file path", files.env_file)?),
        format!("--cpus={}", spec.cpu),
        format!("--memory={}m", spec.mem_mb),
        format!("--memory-swap={}m", spec.mem_mb),
        format!("--pids-limit={PIDS}"),
        "--log-driver=k8s-file".into(),
        format!("--log-opt=path={}", path("log path", files.log)?),
        "--log-opt=max-size=10mb".into(),
        "--userns=auto:size=65536".into(),
        "--cap-drop=ALL".into(),
        "--security-opt=no-new-privileges".into(),
        // A `VOLUME` of the image is a folder of its disk, inside the disk's cap.
        "--image-volume=ignore".into(),
        // The image's own check would run on timers of the host.
        "--no-healthcheck".into(),
        // The host's own proxy settings are none of its business.
        "--http-proxy=false".into(),
    ]);
    out.extend(DNS.map(|d| format!("--dns={d}")));
    let (program, args) = match spec.command.as_deref() {
        Some([program, args @ ..]) => (Some(program), args),
        _ => (None, &[][..]),
    };
    out.extend(program.map(|p| format!("--entrypoint={}", serde_json::json!([p]))));
    out.push(path("sandbox image", &spec.image)?.to_owned());
    out.extend(args.iter().cloned());
    Ok(out)
}

/// The firewall around the sandboxes, for `nft -f`. One reaches the public internet (never mail on
/// port 25) and its own metadata; not the host, the mesh, private networks, the cloud's metadata nor
/// another sandbox, and nothing opens a connection to it. `allow` opens private addresses
/// (`<address>[/<prefix>]:<port>`) to all of them, for tests.
///
/// Its chains come before the agent's other table and Podman's, and what they drop stays dropped.
pub fn sandbox_nftables(allow: &[String]) -> Result<String, RenderError> {
    let ours = "\"blksb*\"";
    let mut open = String::new();
    for one in allow {
        let bad = || RenderError {
            what: "sandbox allow",
            value: one.clone(),
        };
        let (to, port) = one.rsplit_once(':').ok_or_else(bad)?;
        let port: u16 = port.parse().map_err(|_| bad())?;
        check("sandbox allow", to, |c| {
            c.is_ascii_digit() || c == '.' || c == '/'
        })?;
        let _ = writeln!(
            open,
            "    iifname {ours} ip daddr {to} tcp dport {port} accept"
        );
    }
    Ok(format!(
        "# Written by blokctl agent. Do not edit.\n\
         table inet {SANDBOX_TABLE}\ndelete table inet {SANDBOX_TABLE}\n\
         table inet {SANDBOX_TABLE} {{\n  chain input {{\n    type filter hook input priority -10; policy accept;\n\
         {open}\
         \x20   iifname {ours} tcp dport {METADATA_PORT} accept\n    iifname {ours} drop\n  }}\n\
         \x20 chain forward {{\n    type filter hook forward priority -10; policy accept;\n\
         \x20   oifname {ours} ct state established,related accept\n    oifname {ours} drop\n\
         \x20   iifname {ours} ct state established,related accept\n\
         {open}\
         \x20   iifname {ours} meta nfproto ipv6 drop\n\
         \x20   iifname {ours} ip daddr {{ {NOT_PUBLIC} }} reject\n\
         \x20   iifname {ours} tcp dport 25 reject\n  }}\n}}\n"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> Result<SandboxSpec, serde_json::Error> {
        serde_json::from_str(
            r#"{"id":"sbx_1","image":"r.example/tasks/a/b@sha256:4f","command":["node","a b.js"],"cpu":0.25,
            "memMb":256,"diskMb":1024,"target":"running","epoch":1,"metadata":{"PORT":8080}}"#,
        )
    }

    #[test]
    fn a_list_round_trips() -> Result<(), serde_json::Error> {
        let list = SandboxList {
            revision: 7,
            sandboxes: vec![spec()?],
        };
        assert_eq!(list.sandboxes[0].timeout_secs, None);
        assert_eq!(list.sandboxes[0].grace_secs, 10);
        let back: SandboxList = serde_json::from_str(&serde_json::to_string(&list)?)?;
        assert_eq!(back, list);
        Ok(())
    }

    #[test]
    fn secrets_never_print() {
        let mut secrets = SandboxSecrets::default();
        secrets.env.insert("TOKEN".into(), "marker".into());
        assert!(!format!("{secrets:?}").contains("marker"));
    }

    #[test]
    fn slots_do_not_overlap() {
        assert_eq!(sandbox_subnet(0), "10.92.0.0/30");
        assert_eq!(sandbox_gateway(64), "10.92.1.1");
        assert_eq!(sandbox_address(SANDBOX_SLOTS - 1), "10.92.255.254");
        assert_eq!(metadata_url(1), "http://10.92.0.5:9180");
        // Linux takes 15 characters.
        assert!(sandbox_interface(SANDBOX_SLOTS - 1).len() <= 15);
    }

    #[test]
    fn the_arguments_close_it_in() -> Result<(), Box<dyn std::error::Error>> {
        let files = SandboxFiles {
            runtime: "/s/sbx_1/runsc",
            env_file: "/run/e",
            log: "/s/sbx_1/log",
        };
        let args = sandbox_args(&spec()?, &files)?;
        for want in [
            "--runtime=/s/sbx_1/runsc",
            "--memory=256m",
            "--memory-swap=256m",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
            "--userns=auto:size=65536",
            "--restart=no",
            "--http-proxy=false",
        ] {
            assert!(args.iter().any(|a| a == want), "{want} in {args:?}");
        }
        let tail = &args[args.len() - 3..];
        assert_eq!(
            tail,
            [
                "--entrypoint=[\"node\"]",
                "r.example/tasks/a/b@sha256:4f",
                "a b.js"
            ]
        );
        for image in ["--privileged", "a b", "x;y"] {
            let bad = SandboxSpec {
                image: image.into(),
                ..spec()?
            };
            assert!(sandbox_args(&bad, &files).is_err(), "{image}");
        }
        let bad = SandboxSpec {
            cpu: 0.0,
            ..spec()?
        };
        assert!(sandbox_args(&bad, &files).is_err());
        Ok(())
    }

    #[test]
    fn the_firewall_opens_only_what_was_asked() -> Result<(), RenderError> {
        let closed = sandbox_nftables(&[])?;
        assert!(closed.contains("169.254.0.0/16"));
        assert!(!closed.contains("10.1.2.3"));
        let open = sandbox_nftables(&["10.1.2.3:3030".into()])?;
        let rule = "iifname \"blksb*\" ip daddr 10.1.2.3 tcp dport 3030 accept";
        // Forwarded, or an address of the host itself.
        assert_eq!(open.matches(rule).count(), 2);
        for bad in ["10.1.2.3", "x:1", "10.0.0.0/8 accept #:1", "10.1.2.3:99999"] {
            assert!(sandbox_nftables(&[bad.into()]).is_err(), "{bad}");
        }
        Ok(())
    }
}
