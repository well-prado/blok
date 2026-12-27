//! The JSON shapes of `docs/hosts.md` (BLOK Cloud), version 1. Field names are camelCase on the wire.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// The wire version both sides speak.
pub const WIRE_VERSION: u32 = 1;

/// What the control plane wants on one host. The agent refuses a generation lower than its ledger's.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HostConfig {
    pub version: u32,
    pub host_id: String,
    pub generation: u64,
    #[serde(default)]
    pub instances: Vec<InstanceSpec>,
    #[serde(default)]
    pub edge: EdgeConfig,
    #[serde(default)]
    pub wireguard: Option<WireguardConfig>,
    #[serde(default)]
    pub firewall: Option<FirewallConfig>,
    #[serde(default)]
    pub builds: Vec<BuildSpec>,
    #[serde(default)]
    pub jobs: Vec<JobSpec>,
    /// The digests of the app images to keep (the releases a rollback can go to). Beside those that
    /// `instances`, `jobs` and `builds` name, the host may delete the others. Absent: delete none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_images: Option<Vec<String>>,
    /// The host reboots, once: only while it is in the boot this names. Absent: nothing to do.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reboot: Option<RebootSpec>,
}

/// The boot to end (`/proc/sys/kernel/random/boot_id`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RebootSpec {
    pub boot_id: String,
}

impl HostConfig {
    /// The digests and names of the images this host must not delete; `None` when it may delete none.
    pub fn images_in_use(&self) -> Option<BTreeSet<String>> {
        let keep = self.keep_images.as_ref()?.iter().map(String::as_str);
        let named = (self.instances.iter().map(|i| &i.image))
            .chain(self.jobs.iter().map(|j| &j.image))
            .chain(self.builds.iter().map(|b| &b.image))
            .map(|image| {
                image
                    .rsplit_once('@')
                    .map_or(image.as_str(), |(_, digest)| digest)
            });
        Some(keep.chain(named).map(str::to_owned).collect())
    }
}

/// One instance of an app this host runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceSpec {
    pub id: String,
    pub app: String,
    pub release: String,
    pub image: String,
    pub port: u16,
    pub cpu: f64,
    pub mem_mb: u64,
    pub health_path: String,
    pub state: InstanceTarget,
    pub env_version: u64,
    /// The instance sleeps while nobody uses it (CLOUD-263). Absent: it always runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sleep: Option<SleepSpec>,
}

/// When an instance goes to sleep: frozen to the host's disk, and woken by its next request or by the
/// next run, job or cron due.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SleepSpec {
    /// Seconds without a request.
    pub after_secs: u32,
}

/// `running`, or `draining` (already out of every route; stopped after the drain).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InstanceTarget {
    Running,
    Draining,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct EdgeConfig {
    #[serde(default)]
    pub routes: Vec<Route>,
    #[serde(default)]
    pub challenges: Vec<Challenge>,
    #[serde(default)]
    pub certs: Vec<CertRef>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Route {
    pub host: String,
    pub app: String,
    pub upstreams: Vec<String>,
    #[serde(default)]
    pub cert_id: Option<String>,
    #[serde(default)]
    pub redirect_http: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Challenge {
    pub token: String,
    pub key_authorization: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CertRef {
    pub id: String,
    pub hostnames: Vec<String>,
    pub version: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WireguardConfig {
    pub address: String,
    pub listen_port: u16,
    #[serde(default)]
    pub peers: Vec<WireguardPeer>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WireguardPeer {
    pub host_id: String,
    pub public_key: String,
    pub endpoint: String,
    pub allowed_ips: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FirewallConfig {
    pub public_tcp: Vec<u16>,
    pub public_udp: Vec<u16>,
    pub mesh_cidr: String,
}

/// An image build a builder host runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildSpec {
    pub id: String,
    pub app: String,
    pub release: String,
    pub git: GitSource,
    pub image: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitSource {
    pub url: String,
    #[serde(rename = "ref")]
    pub git_ref: String,
    pub path: String,
    /// The repository is private: the agent asks the control plane for a header to fetch it with.
    #[serde(default)]
    pub auth: bool,
}

/// A one-off command of an app (`blokctl cloud run`), with the app's image and environment. It stays
/// in the config until the control plane has its result; the agent runs an id once.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobSpec {
    pub id: String,
    pub app: String,
    pub image: String,
    pub argv: Vec<String>,
    pub cpu: f64,
    pub mem_mb: u64,
    pub timeout_secs: u32,
}

/// What the agent sends on every heartbeat (`POST /agent/v1/heartbeat`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Inventory {
    pub version: u32,
    pub host_id: String,
    pub agent_version: String,
    pub generation_applied: u64,
    pub collected_at: String,
    pub resources: Resources,
    #[serde(default)]
    pub instances: Vec<InstanceStatus>,
    #[serde(default)]
    pub builds: Vec<BuildStatus>,
    #[serde(default)]
    pub jobs: Vec<JobStatus>,
    /// What this host's edge answered in the last minutes, per app. A minute is sent more than once:
    /// the last one counts. Absent: this host counts no requests (no edge, Caddy, or an edge not read yet).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traffic: Option<Vec<AppTraffic>>,
    /// The log lines kept here; absent: this host keeps none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logs: Option<LogStoreStatus>,
    /// The boot the host is in; absent: this host does not reboot when asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot: Option<BootStatus>,
    #[serde(default)]
    pub error: Option<String>,
}

/// The boot a host is in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BootStatus {
    pub id: String,
    /// An update waits for a reboot, such as a new kernel.
    pub reboot_required: bool,
}

/// One app's requests through one host's edge in one minute.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppTraffic {
    pub app: String,
    /// Its first second (RFC 3339, UTC).
    pub minute: String,
    pub requests: u64,
    /// Those answered 5xx, by the app or by the edge when no instance took them.
    pub errors: u64,
    /// Milliseconds until each answer began, added up.
    pub time_ms: u64,
}

/// How a host keeps its apps' log lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogStoreStatus {
    pub days: u32,
    pub cap_bytes: u64,
    pub used_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Resources {
    pub cpu: f64,
    pub mem_mb: u64,
    pub disk_gb: u64,
    pub used_cpu: f64,
    pub used_mem_mb: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceStatus {
    pub id: String,
    pub app: String,
    pub release: String,
    pub state: InstanceState,
    pub restarts: u32,
    pub cpu_pct: f64,
    pub mem_mb: u64,
    pub inflight: f64,
    pub rps: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InstanceState {
    Starting,
    Healthy,
    Unhealthy,
    Draining,
    Stopped,
    /// Frozen to disk; the next request wakes it.
    Asleep,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildStatus {
    pub id: String,
    pub state: BuildState,
    #[serde(default)]
    pub digest: Option<String>,
    #[serde(default)]
    pub log_tail: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
}

/// Where a build or a job is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BuildState {
    Queued,
    Running,
    Succeeded,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobStatus {
    pub id: String,
    /// `succeeded` is exit code 0.
    pub state: BuildState,
    #[serde(default)]
    pub exit_code: Option<i32>,
    /// The last lines of its output, oldest first.
    #[serde(default)]
    pub lines: Vec<OutputLine>,
    #[serde(default)]
    pub error: Option<String>,
}

/// One line an app or a job wrote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputLine {
    pub at: String,
    pub stream: String,
    pub text: String,
}

/// The control plane's answer to a heartbeat.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HeartbeatReply {
    #[serde(default)]
    pub config: Option<HostConfig>,
    #[serde(default)]
    pub log_requests: Vec<LogRequest>,
    #[serde(default)]
    pub next_heartbeat_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogRequest {
    pub id: String,
    pub instance: String,
    pub tail: u32,
    /// Asks for kept lines of an app instead, whatever `instance` says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history: Option<HistoryQuery>,
}

/// The newest `limit` kept lines of `app` from `from` up to, not including, `to` (RFC 3339).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryQuery {
    pub app: String,
    pub from: String,
    pub to: String,
    /// Only lines with this text, in any case.
    #[serde(default)]
    pub q: String,
    /// Only warnings and errors.
    #[serde(default)]
    pub warn: bool,
    pub limit: u32,
}

/// `POST /agent/v1/enroll` body.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnrollRequest {
    pub token: String,
    pub csr_pem: String,
    pub wg_public_key: String,
    pub facts: HostFacts,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostFacts {
    pub os: String,
    pub arch: String,
    pub cpu: f64,
    pub mem_mb: u64,
    pub disk_gb: u64,
    pub agent_version: String,
}

/// `POST /agent/v1/enroll` answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnrollReply {
    pub host_id: String,
    pub agent_token: String,
    pub cert_pem: String,
    pub ca_pem: String,
    pub mesh_address: String,
    pub control_url: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The `HostConfig` example of `docs/hosts.md` parses and round-trips.
    #[test]
    fn host_config_example_parses() -> Result<(), serde_json::Error> {
        let text = r#"{"version":1,"hostId":"hst_7a1","generation":42,
          "instances":[{"id":"ins_9f2","app":"app_shop","release":"rel_12","image":"r/a@sha256:4f","port":20001,"cpu":0.5,"memMb":512,"healthPath":"/ready","state":"running","envVersion":3}],
          "edge":{"routes":[{"host":"shop.example.com","app":"app_shop","upstreams":["10.90.0.1:20001"],"certId":"crt_1","redirectHttp":true}],
                  "challenges":[{"token":"abc","keyAuthorization":"abc.thumb"}],"certs":[{"id":"crt_1","hostnames":["shop.example.com"],"version":1}]},
          "wireguard":{"address":"10.90.0.1/32","listenPort":51820,"peers":[{"hostId":"hst_7a2","publicKey":"k","endpoint":"203.0.113.11:51820","allowedIps":["10.90.0.2/32"]}]},
          "firewall":{"publicTcp":[22,80,443],"publicUdp":[51820],"meshCidr":"10.90.0.0/16"},
          "builds":[{"id":"bld_3","app":"app_shop","release":"rel_12","git":{"url":"https://github.com/acme/shop.git","ref":"4f2c","path":"."},"image":"apps/shop:rel_12"}]}"#;
        let cfg: HostConfig = serde_json::from_str(text)?;
        assert_eq!(cfg.generation, 42);
        assert_eq!(cfg.instances[0].state, InstanceTarget::Running);
        assert_eq!(cfg.builds[0].git.git_ref, "4f2c");
        let back: HostConfig = serde_json::from_str(&serde_json::to_string(&cfg)?)?;
        assert_eq!(back, cfg);
        Ok(())
    }

    #[test]
    fn inventory_example_parses() -> Result<(), serde_json::Error> {
        let text = r#"{"version":1,"hostId":"hst_7a1","agentVersion":"3.0.0","generationApplied":42,"collectedAt":"2026-12-21T14:00:00Z",
          "resources":{"cpu":4,"memMb":8192,"diskGb":80,"usedCpu":1.5,"usedMemMb":2048},
          "instances":[{"id":"ins_9f2","app":"app_shop","release":"rel_12","state":"healthy","restarts":0,"cpuPct":12.5,"memMb":180,"inflight":3,"rps":41.2}],
          "builds":[{"id":"bld_3","state":"running","digest":null,"logTail":"STEP 3/9","error":null}],"error":null}"#;
        let inv: Inventory = serde_json::from_str(text)?;
        assert_eq!(inv.instances[0].state, InstanceState::Healthy);
        assert_eq!(inv.builds[0].state, BuildState::Running);
        Ok(())
    }
}
