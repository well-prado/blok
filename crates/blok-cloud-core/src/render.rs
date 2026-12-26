//! Renders the parts of a [`HostConfig`](crate::HostConfig) into the files the host's own tools read:
//! a `wg-quick` config, an nftables ruleset, a Podman Quadlet unit per instance and the JSON Caddy's
//! admin API loads. Pure: the agent writes the text where it belongs and reloads the tool.
//!
//! Every value from the config is checked against the characters its place allows, so a value can
//! never add a line, a rule or a placeholder: a value that does not fit is a [`RenderError`].

use std::collections::BTreeMap;

use serde_json::{Value, json};

use crate::sandbox::METADATA_PORT;
use crate::types::{
    Challenge, EdgeConfig, FirewallConfig, InstanceSpec, JobSpec, Route, WireguardConfig,
};

/// The `WireGuard` interface the agent brings up (`wg-quick up blok0`).
pub const WG_INTERFACE: &str = "blok0";
/// The nftables table the agent owns; [`nftables`] replaces it whole.
pub const NFT_TABLE: &str = "blok";
/// Caddy's admin API: a socket in Caddy's home (`0750`), never a TCP port. Instances share the host's
/// network, so a port on loopback would let any app read the certificates' keys and reroute the edge.
pub const CADDY_ADMIN: &str = "unix//var/lib/caddy/admin.sock";
/// The `Host` a request to [`CADDY_ADMIN`] carries (Caddy refuses any other).
pub const CADDY_ADMIN_ORIGIN: &str = "localhost";
/// The `@id` of the config the agent loads: `GET /id/blok` answers 200 while Caddy still holds it.
pub const CADDY_CONFIG_ID: &str = "blok";
/// The network of the instances: each has a `/30` of its own in it, told by its port ([`app_subnet`]).
pub const APPS_CIDR: &str = "10.91.0.0/16";
/// Where clouds answer a machine's metadata: link-local on all of them, plus Azure's own host address.
const METADATA_V4: &str = "169.254.0.0/16, 168.63.129.16";
const METADATA_V6: &str = "fd00:ec2::254";
/// Grace an instance's container gets between `SIGTERM` and `SIGKILL`.
pub const STOP_TIMEOUT_SECS: u32 = 40;

/// A config value that cannot be placed where it goes.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid {what}: {value:?}")]
pub struct RenderError {
    pub what: &'static str,
    pub value: String,
}

pub(crate) fn check<'a>(
    what: &'static str,
    value: &'a str,
    allowed: impl Fn(char) -> bool,
) -> Result<&'a str, RenderError> {
    if !value.is_empty() && value.chars().all(allowed) {
        return Ok(value);
    }
    Err(RenderError {
        what,
        value: value.to_owned(),
    })
}

pub(crate) fn ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || "_.-".contains(c)
}

fn address(c: char) -> bool {
    c.is_ascii_hexdigit() || ".:/[]".contains(c)
}

fn hostname(c: char) -> bool {
    c.is_ascii_alphanumeric() || ".-*".contains(c)
}

fn upstream(c: char) -> bool {
    c.is_ascii_alphanumeric() || ".-:[]".contains(c)
}

/// Any printable non-space character but the ones systemd, Caddy and shells give a meaning to.
pub(crate) fn path_or_ref(c: char) -> bool {
    c.is_ascii_graphic() && !"%${}\"'\\`;".contains(c)
}

/// The `wg-quick` config of the mesh interface. The private key stays in its file
/// (`private_key_path`, `0600`): `PostUp` loads it, so it is never in this text.
pub fn wireguard_conf(wg: &WireguardConfig, private_key_path: &str) -> Result<String, RenderError> {
    let mut out = format!(
        "# Written by blokctl agent from the control plane's HostConfig. Do not edit.\n\
         [Interface]\nAddress = {}\nListenPort = {}\nPostUp = wg set %i private-key {}\n",
        check("wireguard address", &wg.address, address)?,
        wg.listen_port,
        check("private key path", private_key_path, path_or_ref)?,
    );
    for peer in &wg.peers {
        out.push_str(&peer_section(peer)?);
    }
    Ok(out)
}

fn peer_section(peer: &crate::types::WireguardPeer) -> Result<String, RenderError> {
    let allowed = peer
        .allowed_ips
        .iter()
        .map(|ip| check("peer allowedIps", ip, address))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(format!(
        "\n[Peer]\n# {}\nPublicKey = {}\nEndpoint = {}\nAllowedIPs = {}\nPersistentKeepalive = 25\n",
        check("peer hostId", &peer.host_id, ident)?,
        check("peer publicKey", &peer.public_key, |c| {
            c.is_ascii_alphanumeric() || "+/=".contains(c)
        })?,
        check("peer endpoint", &peer.endpoint, upstream)?,
        allowed.join(", "),
    ))
}

/// The host's nftables ruleset, for `nft -f`: it replaces table `inet blok` in one transaction.
/// Loopback, established flows and ICMP (IPv6 needs it for neighbour discovery) pass; the public
/// ports of the config pass from anywhere; everything else only from the mesh CIDR.
///
/// Apps and image builds sit on bridges, so what they send is forwarded. They reach the internet,
/// and neither another app, the mesh, nor the cloud's metadata service, which would hand out the
/// host's own identity. DNS passes, since some clouds serve it on the metadata address. New
/// connections to an app come from the mesh (another host's edge) or from the host itself. A sandbox
/// reads its metadata from the host; the rest around it is [`crate::sandbox::sandbox_nftables`]'s.
pub fn nftables(fw: &FirewallConfig) -> Result<String, RenderError> {
    let mesh = check("firewall meshCidr", &fw.mesh_cidr, address)?;
    let family = if mesh.contains(':') { "ip6" } else { "ip" };
    let ports = |list: &[u16]| {
        list.iter()
            .map(u16::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let rules = [("tcp", &fw.public_tcp), ("udp", &fw.public_udp)]
        .into_iter()
        .filter(|(_, list)| !list.is_empty())
        .map(|(proto, list)| format!("    {proto} dport {{ {} }} accept\n", ports(list)))
        .collect::<Vec<_>>()
        .concat();
    Ok(format!(
        "# Written by blokctl agent from the control plane's HostConfig. Do not edit.\n\
         table inet {NFT_TABLE}\ndelete table inet {NFT_TABLE}\n\
         table inet {NFT_TABLE} {{\n  chain input {{\n    type filter hook input priority 0; policy drop;\n\
         \x20   iif \"lo\" accept\n    ct state established,related accept\n    ct state invalid drop\n\
         \x20   meta l4proto {{ icmp, ipv6-icmp }} accept\n{rules}\
         \x20   {family} saddr {mesh} accept\n\
         \x20   iifname \"blksb*\" tcp dport {METADATA_PORT} accept\n  }}\n\
         \x20 chain forward {{\n    type filter hook forward priority 0; policy accept;\n\
         \x20   ct state established,related accept\n\
         \x20   ip daddr {{ {METADATA_V4} }} meta l4proto {{ tcp, udp }} th dport 53 accept\n\
         \x20   ip daddr {{ {METADATA_V4} }} reject\n    ip6 daddr {METADATA_V6} reject\n\
         \x20   iifname != \"{WG_INTERFACE}\" ip daddr {APPS_CIDR} reject\n\
         \x20   iifname != \"{WG_INTERFACE}\" {family} daddr {mesh} reject\n  }}\n}}\n"
    ))
}

/// The `/30` of the instance on `port`: gateway `.1`, instance `.2`. The control plane gives every
/// instance of a host its own port out of 10,000, and 16,384 of these fit in [`APPS_CIDR`].
pub fn app_subnet(port: u16) -> String {
    let first = (port % 16_384) * 4;
    format!("10.91.{}.{}/30", first >> 8, first & 0xff)
}

/// The address of the instance on `port` in its own network, where the edge's gate dials one that may
/// sleep.
pub fn app_address(port: u16) -> String {
    let second = (port % 16_384) * 4 + 2;
    format!("10.91.{}.{}", second >> 8, second & 0xff)
}

/// The Podman network of the instance on `port`.
pub fn app_network(port: u16) -> String {
    format!("blok-p{port}")
}

/// How many jobs may have a network at once ([`job_subnet`]).
pub const JOB_SLOTS: u16 = 256;

/// The bytes a job may write to its container's disk: the kernel refuses a larger file
/// ([`job_args`]) and the agent stops the job once all it wrote is past it.
pub const JOB_DISK_BYTES: u64 = 1 << 30;

/// The `/30` of a job's network, `slot` below [`JOB_SLOTS`]: past the ones of the instances' ports.
pub fn job_subnet(slot: u16) -> String {
    app_subnet(14_000 + slot % JOB_SLOTS)
}

/// The `podman` arguments that start one job in the background: its own network and users, no
/// capability, capped CPU and memory. Unlike an instance's ([`quadlet`]) its root is writable, since
/// `blokctl check` writes schemas into the app's `.blok/`; what it writes goes with the container
/// and stays under [`JOB_DISK_BYTES`]. A `VOLUME` of the image lives in memory, inside
/// the job's own cap, not on the host's disk.
/// Podman stops it after `timeout_secs`. The container stays after it ends, with its exit code and
/// output, until the agent removes it.
pub fn job_args(
    job: &JobSpec,
    image: &str,
    env_file_path: &str,
) -> Result<Vec<String>, RenderError> {
    let id = check("job id", &job.id, ident)?;
    let bad = |what: &'static str, value: String| Err(RenderError { what, value });
    if !(job.cpu.is_finite() && job.cpu > 0.0) || job.mem_mb == 0 || job.timeout_secs == 0 {
        return bad(
            "job limits",
            format!(
                "cpu {} memMb {} timeoutSecs {}",
                job.cpu, job.mem_mb, job.timeout_secs
            ),
        );
    }
    let Some((program, args)) = job.argv.split_first().filter(|(p, _)| !p.is_empty()) else {
        return bad("job argv", format!("{:?}", job.argv));
    };
    if image.starts_with('-') {
        return bad("job image", image.to_owned());
    }
    let mut out: Vec<String> = ["run", "--detach", "--quiet"].map(str::to_owned).to_vec();
    out.extend([
        format!("--name=blok-{id}"),
        format!("--network=blok-{id}"),
        format!("--label=blok.job={id}"),
        format!("--label=blok.app={}", check("job app", &job.app, ident)?),
        format!(
            "--env-file={}",
            check("env file path", env_file_path, path_or_ref)?
        ),
        format!("--timeout={}", job.timeout_secs),
        format!("--cpus={}", job.cpu),
        format!("--memory={}m", job.mem_mb),
        "--log-driver=k8s-file".into(),
        "--log-opt=max-size=10mb".into(),
        "--userns=auto:size=65536".into(),
        format!("--ulimit=fsize={JOB_DISK_BYTES}:{JOB_DISK_BYTES}"),
        "--image-volume=tmpfs".into(),
        "--tmpfs=/tmp".into(),
        "--cap-drop=ALL".into(),
        "--security-opt=no-new-privileges".into(),
        format!("--entrypoint={}", serde_json::json!([program])),
        check("job image", image, path_or_ref)?.to_owned(),
    ]);
    out.extend(args.iter().cloned());
    Ok(out)
}

/// What the unit of an instance that may sleep needs besides ([`quadlet`]).
#[derive(Debug, Clone, Copy)]
pub struct Sleeper<'a> {
    /// The OCI runtime that restores it.
    pub runtime: &'a str,
}

/// Starts the line of a unit ([`quadlet`]) that says where the instance's output goes.
pub const LOG_ARGS: &str = "PodmanArgs=--log-driver=k8s-file";

/// The hardware address of the instance on `port`: its own, locally administered.
fn app_mac(port: u16) -> String {
    let [high, low] = port.to_be_bytes();
    format!("02:62:6c:6b:{high:02x}:{low:02x}")
}

/// The Podman Quadlet unit (`/etc/containers/systemd/blok-<id>.container`) of one instance.
///
/// The instance has its own network ([`app_network`], which the agent creates) and its own range of
/// users, so root inside is nobody on the host. It listens on `PORT=<port>` (which `blokctl serve`
/// reads), published on `bind`, the host's mesh address: an edge on any host dials
/// `<mesh address>:<port>` as the route's upstreams say. The root filesystem is read-only with a tmpfs
/// `/tmp`, every capability dropped and no privilege gain; CPU and memory are capped by the config.
/// A `VOLUME` of the image is in that memory too: Podman's default is a folder on the host's disk with
/// no limit, which goes with the container all the same.
/// Its output goes to the file `log`, which outlives its containers.
/// After a reboot the mesh address may come up later than the unit, so it retries without a limit.
///
/// One that may sleep runs under `sleeper`'s runtime and publishes no port: the edge's gate listens on
/// `<mesh address>:<port>` and dials [`app_address`]. Freezing it ends its container with exit code 0,
/// so only a failure starts the unit again. Its hardware address stays the same in every container,
/// since a restored one keeps the network state it was frozen with.
pub fn quadlet(
    spec: &InstanceSpec,
    bind: &str,
    env_file_path: &str,
    log: &str,
    sleeper: Option<&Sleeper<'_>>,
) -> Result<String, RenderError> {
    let id = check("instance id", &spec.id, ident)?;
    if !(spec.cpu.is_finite() && spec.cpu > 0.0) || spec.mem_mb == 0 {
        return Err(RenderError {
            what: "instance limits",
            value: format!("cpu {} memMb {}", spec.cpu, spec.mem_mb),
        });
    }
    let bind = check("instance bind", bind, address)?;
    let port = spec.port;
    let (publish, runtime, restart) = match sleeper {
        None => (
            format!("PublishPort={bind}:{port}:{port}\n"),
            String::new(),
            "always",
        ),
        Some(s) => (
            String::new(),
            format!(
                "PodmanArgs=--runtime={} --mac-address={}\n",
                check("instance runtime", s.runtime, path_or_ref)?,
                app_mac(port),
            ),
            "on-failure",
        ),
    };
    Ok(format!(
        "# Written by blokctl agent from the control plane's HostConfig. Do not edit.\n\
         [Unit]\nDescription=BLOK app {app} instance {id} ({release})\nStartLimitIntervalSec=0\n\n\
         [Container]\nContainerName=blok-{id}\nImage={image}\nNetwork={net}\n\
         {publish}UserNS=auto:size=65536\n\
         Environment=PORT={port}\nEnvironmentFile={env}\n\
         Label=blok.instance={id}\nLabel=blok.app={app}\nLabel=blok.release={release}\n\
         PodmanArgs=--cpus={cpu} --memory={mem}m --image-volume=tmpfs\n{runtime}\
         {LOG_ARGS} --log-opt=max-size=20mb --log-opt=path={log}\n\
         ReadOnly=true\nTmpfs=/tmp\nDropCapability=ALL\nNoNewPrivileges=true\n\n\
         [Service]\nRestart={restart}\nRestartSec=2\nTimeoutStopSec={STOP_TIMEOUT_SECS}\n\n\
         [Install]\nWantedBy=multi-user.target\n",
        app = check("instance app", &spec.app, ident)?,
        release = check("instance release", &spec.release, ident)?,
        image = check("instance image", &spec.image, path_or_ref)?,
        net = app_network(spec.port),
        env = check("env file path", env_file_path, path_or_ref)?,
        cpu = spec.cpu,
        mem = spec.mem_mb,
        log = check("instance log", log, path_or_ref)?,
    ))
}

/// The JSON for Caddy's `POST /load`, from the edge config and the certificates the agent fetched
/// (`cert id -> (chain PEM, key PEM)`), with the admin API kept at `admin` (Caddy's own address syntax).
///
/// The PEM text goes in the config, not the agent's `0600` files: Caddy runs as its own user and
/// cannot read them. `persist: false` keeps Caddy from saving the config, and so the keys, to disk.
///
/// Two servers: `:443` proxies every route by `Host` (automatic HTTPS off, since certificates come
/// from the control plane), and `:80` answers the ACME HTTP-01
/// challenges first, then redirects to HTTPS a route with `redirectHttp` whose certificate is
/// loaded, and proxies the others. A route's upstreams are tried round robin for up to 5 s, and an
/// upstream that failed is skipped for 30 s.
pub fn caddy_json(
    edge: &EdgeConfig,
    certs: &BTreeMap<String, (String, String)>,
    admin: &str,
) -> Result<Value, RenderError> {
    let mut https = Vec::new();
    let mut http = edge
        .challenges
        .iter()
        .map(challenge_route)
        .collect::<Result<Vec<_>, _>>()?;
    for route in &edge.routes {
        let proxy = proxy_route(route)?;
        let has_cert = route
            .cert_id
            .as_ref()
            .is_some_and(|id| certs.contains_key(id));
        if route.redirect_http && has_cert {
            http.push(redirect_route(&route.host));
        } else {
            http.push(proxy.clone());
        }
        https.push(proxy);
    }
    let load_pem = certs
        .iter()
        .map(|(id, (chain, key))| {
            Ok(json!({
                "certificate": check_pem("certificate", chain)?,
                "key": check_pem("certificate key", key)?,
                "tags": [check("cert id", id, ident)?],
            }))
        })
        .collect::<Result<Vec<_>, RenderError>>()?;
    Ok(json!({
        "admin": {
            "listen": check("caddy admin address", admin, path_or_ref)?,
            "origins": [if admin.starts_with("unix/") { CADDY_ADMIN_ORIGIN } else { admin }],
            "config": { "persist": false }
        },
        "apps": {
            "http": { "servers": {
                "blok_https": {
                    "@id": CADDY_CONFIG_ID,
                    "listen": [":443"],
                    "routes": https,
                    "tls_connection_policies": [{}],
                    "automatic_https": { "disable": true }
                },
                "blok_http": {
                    "listen": [":80"],
                    "routes": http,
                    "automatic_https": { "disable": true }
                }
            }},
            "tls": { "certificates": { "load_pem": load_pem } }
        }
    }))
}

/// PEM text with nothing Caddy would expand (`{`); the value itself never enters the error.
fn check_pem<'a>(what: &'static str, pem: &'a str) -> Result<&'a str, RenderError> {
    let allowed = |c: char| c.is_ascii_alphanumeric() || "+/=- \r\n".contains(c);
    if pem.starts_with("-----BEGIN ") && pem.chars().all(allowed) {
        return Ok(pem);
    }
    Err(RenderError {
        what,
        value: "not PEM text".to_owned(),
    })
}

fn challenge_route(c: &Challenge) -> Result<Value, RenderError> {
    let token_char = |ch: char| ch.is_ascii_alphanumeric() || "_-".contains(ch);
    let token = check("challenge token", &c.token, token_char)?;
    let key_auth = check("challenge keyAuthorization", &c.key_authorization, |ch| {
        token_char(ch) || ch == '.'
    })?;
    Ok(json!({
        "match": [{ "path": [format!("/.well-known/acme-challenge/{token}")] }],
        "handle": [{
            "handler": "static_response",
            "status_code": 200,
            "headers": { "Content-Type": ["text/plain"] },
            "body": key_auth
        }],
        "terminal": true
    }))
}

fn redirect_route(host: &str) -> Value {
    json!({
        "match": [{ "host": [host] }],
        "handle": [{
            "handler": "static_response",
            "status_code": 308,
            "headers": { "Location": ["https://{http.request.host}{http.request.uri}"] }
        }],
        "terminal": true
    })
}

fn proxy_route(route: &Route) -> Result<Value, RenderError> {
    let host = check("route host", &route.host, hostname)?;
    let upstreams = route
        .upstreams
        .iter()
        .map(|u| Ok(json!({ "dial": check("route upstream", u, upstream)? })))
        .collect::<Result<Vec<_>, RenderError>>()?;
    Ok(json!({
        "match": [{ "host": [host] }],
        "handle": [{
            "handler": "reverse_proxy",
            "upstreams": upstreams,
            "load_balancing": {
                "selection_policy": { "policy": "round_robin" },
                "try_duration": "5s",
                "try_interval": "250ms"
            },
            "health_checks": { "passive": { "fail_duration": "30s", "max_fails": 1 } }
        }],
        "terminal": true
    }))
}

#[cfg(test)]
mod tests;
