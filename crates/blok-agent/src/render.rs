//! Text the agent hands to host tools: Quadlet units, `WireGuard` and `nftables` configs, Caddy JSON.
//! Pure functions. `blok-cloud-core::render` is meant to own these (shared with the control plane);
//! until it lands on this branch the agent keeps its own copies here, with the same shapes.

use std::fmt::Write as _;

use blok_cloud_core::types::{EdgeConfig, FirewallConfig, InstanceSpec, WireguardConfig};
use serde_json::{Value, json};

/// Quotes one argument for `sh` (single quotes; a `'` inside becomes `'\''`).
pub fn shell_quote(arg: &str) -> String {
    if !arg.is_empty()
        && arg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./:=@,+%".contains(&b))
    {
        return arg.to_owned();
    }
    format!("'{}'", arg.replace('\'', "'\\''"))
}

/// A command line with every argument quoted (for logs and unit `Exec` lines).
pub fn shell_line(args: &[&str]) -> String {
    args.iter()
        .map(|a| shell_quote(a))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The systemd unit name of an instance.
pub fn unit_name(instance: &str) -> String {
    format!("blok-{instance}.service")
}

/// Values in a unit file cannot hold a newline; anything else is taken literally by Quadlet keys
/// used here.
fn unit_value(v: &str) -> String {
    v.replace(['\n', '\r'], " ")
}

/// The Quadlet `.container` unit of an instance: published on `bind:port`, its env file, CPU and
/// memory limits, dropped capabilities and a read-only root (plan §2.9).
pub fn quadlet(spec: &InstanceSpec, bind: &str, env_file: Option<&str>) -> String {
    let mut s = String::new();
    let _ = writeln!(
        s,
        "# Written by blok-agent. Do not edit: the agent rewrites it."
    );
    let _ = writeln!(s, "[Unit]");
    let _ = writeln!(
        s,
        "Description=BLOK instance {} ({} {})",
        unit_value(&spec.id),
        unit_value(&spec.app),
        unit_value(&spec.release)
    );
    let _ = writeln!(s, "\n[Container]");
    let _ = writeln!(s, "ContainerName=blok-{}", unit_value(&spec.id));
    let _ = writeln!(s, "Image={}", unit_value(&spec.image));
    let _ = writeln!(
        s,
        "PublishPort={}:{}:{}",
        unit_value(bind),
        spec.port,
        spec.port
    );
    let _ = writeln!(s, "Environment=PORT={}", spec.port);
    if let Some(file) = env_file {
        let _ = writeln!(s, "EnvironmentFile={}", unit_value(file));
    }
    let _ = writeln!(s, "Label=blok.instance={}", unit_value(&spec.id));
    let _ = writeln!(s, "Label=blok.release={}", unit_value(&spec.release));
    let _ = writeln!(s, "Label=blok.envVersion={}", spec.env_version);
    let _ = writeln!(s, "DropCapability=ALL");
    let _ = writeln!(s, "NoNewPrivileges=true");
    let _ = writeln!(s, "ReadOnly=true");
    let _ = writeln!(
        s,
        "PodmanArgs=--cpus={} --memory={}m",
        spec.cpu, spec.mem_mb
    );
    let _ = writeln!(s, "\n[Service]\nRestart=always\nTimeoutStopSec=30");
    let _ = writeln!(s, "\n[Install]\nWantedBy=multi-user.target");
    s
}

/// The `wg-quick` config of the mesh interface (written `0600`: it holds the private key).
pub fn wireguard_conf(wg: &WireguardConfig, private_key: &str) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "[Interface]");
    let _ = writeln!(s, "Address = {}", unit_value(&wg.address));
    let _ = writeln!(s, "ListenPort = {}", wg.listen_port);
    let _ = writeln!(s, "PrivateKey = {}", unit_value(private_key.trim()));
    for peer in &wg.peers {
        let _ = writeln!(s, "\n# {}", unit_value(&peer.host_id));
        let _ = writeln!(s, "[Peer]");
        let _ = writeln!(s, "PublicKey = {}", unit_value(&peer.public_key));
        let _ = writeln!(s, "Endpoint = {}", unit_value(&peer.endpoint));
        let _ = writeln!(
            s,
            "AllowedIPs = {}",
            unit_value(&peer.allowed_ips.join(", "))
        );
        let _ = writeln!(s, "PersistentKeepalive = 25");
    }
    s
}

fn port_set(ports: &[u16]) -> String {
    ports
        .iter()
        .map(u16::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// The `nftables` ruleset: `publicTcp`/`publicUdp` open to the world, everything else only to the mesh
/// on `iface`. Replaces the `inet blok` table as one transaction (`nft -f`).
pub fn nftables(fw: &FirewallConfig, iface: &str) -> String {
    let mut s = String::from("table inet blok {}\nflush table inet blok\ntable inet blok {\n");
    s.push_str("  chain input {\n    type filter hook input priority 0; policy drop;\n");
    s.push_str("    ct state established,related accept\n    iif \"lo\" accept\n");
    s.push_str("    meta l4proto { icmp, ipv6-icmp } accept\n");
    if !fw.public_tcp.is_empty() {
        let _ = writeln!(s, "    tcp dport {{ {} }} accept", port_set(&fw.public_tcp));
    }
    if !fw.public_udp.is_empty() {
        let _ = writeln!(s, "    udp dport {{ {} }} accept", port_set(&fw.public_udp));
    }
    let cidr: String = fw
        .mesh_cidr
        .chars()
        .take_while(|c| c.is_ascii_hexdigit() || ".:/".contains(*c))
        .collect();
    let _ = writeln!(s, "    iifname \"{iface}\" ip saddr {cidr} accept");
    s.push_str("  }\n}\n");
    s
}

/// A certificate the edge serves, with its PEMs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EdgeCert {
    pub id: String,
    pub hostnames: Vec<String>,
    pub chain_pem: String,
    pub key_pem: String,
}

/// The Caddy config (`POST /load`): `:443` routes by host with the control plane's certificates (no
/// automatic HTTPS), `:80` answers ACME challenges, redirects or proxies.
pub fn caddy_json(edge: &EdgeConfig, certs: &[EdgeCert], admin_listen: &str) -> Value {
    let challenges: Vec<Value> = edge
        .challenges
        .iter()
        .map(|c| {
            json!({
                "match": [{ "path": [format!("/.well-known/acme-challenge/{}", c.token)] }],
                "handle": [{ "handler": "static_response", "status_code": 200, "body": c.key_authorization }],
                "terminal": true
            })
        })
        .collect();
    let mut plain_routes = challenges;
    let mut tls_routes = Vec::new();
    for route in &edge.routes {
        let proxy = json!({
            "handler": "reverse_proxy",
            "upstreams": route.upstreams.iter().map(|u| json!({ "dial": u })).collect::<Vec<_>>(),
            "load_balancing": { "selection_policy": { "policy": "least_conn" } }
        });
        let matcher = json!([{ "host": [route.host] }]);
        tls_routes.push(json!({ "match": matcher, "handle": [proxy], "terminal": true }));
        let plain = if route.redirect_http {
            json!({ "handler": "static_response", "status_code": 308,
                    "headers": { "Location": ["https://{http.request.host}{http.request.uri}"] } })
        } else {
            proxy
        };
        plain_routes.push(json!({ "match": matcher, "handle": [plain], "terminal": true }));
    }
    let pems: Vec<Value> = certs
        .iter()
        .map(|c| json!({ "certificate": c.chain_pem, "key": c.key_pem, "tags": [c.id] }))
        .collect();
    json!({
        "admin": { "listen": admin_listen },
        "apps": {
            "http": { "servers": {
                "https": { "listen": [":443"], "routes": tls_routes,
                           "tls_connection_policies": [{}], "automatic_https": { "disable": true } },
                "http": { "listen": [":80"], "routes": plain_routes,
                          "automatic_https": { "disable": true } }
            } },
            "tls": { "certificates": { "load_pem": pems } }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use blok_cloud_core::types::{InstanceTarget, WireguardPeer};

    #[test]
    fn quotes_shell_arguments() {
        assert_eq!(shell_quote("apps/shop:rel_1"), "apps/shop:rel_1");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's; rm -rf /"), "'it'\\''s; rm -rf /'");
        assert_eq!(shell_quote(""), "''");
        assert_eq!(shell_line(&["podman", "pull", "x y"]), "podman pull 'x y'");
    }

    #[test]
    fn quadlet_has_limits_and_env() {
        let spec = InstanceSpec {
            id: "ins_1".into(),
            app: "app_a".into(),
            release: "rel_1".into(),
            image: "img@sha256:1".into(),
            port: 20001,
            cpu: 0.5,
            mem_mb: 512,
            health_path: "/ready".into(),
            state: InstanceTarget::Running,
            env_version: 3,
        };
        let unit = quadlet(&spec, "10.90.0.1", Some("/run/blok-agent/env/ins_1.env"));
        assert!(unit.contains("PublishPort=10.90.0.1:20001:20001"));
        assert!(unit.contains("EnvironmentFile=/run/blok-agent/env/ins_1.env"));
        assert!(unit.contains("PodmanArgs=--cpus=0.5 --memory=512m"));
        assert!(unit.contains("Label=blok.envVersion=3"));
    }

    #[test]
    fn wireguard_and_nftables_render() {
        let wg = WireguardConfig {
            address: "10.90.0.1/32".into(),
            listen_port: 51820,
            peers: vec![WireguardPeer {
                host_id: "hst_2".into(),
                public_key: "pk".into(),
                endpoint: "203.0.113.11:51820".into(),
                allowed_ips: vec!["10.90.0.2/32".into()],
            }],
        };
        let conf = wireguard_conf(&wg, "priv\n");
        assert!(conf.contains("PrivateKey = priv\n"));
        assert!(conf.contains("AllowedIPs = 10.90.0.2/32"));
        let fw = FirewallConfig {
            public_tcp: vec![22, 80, 443],
            public_udp: vec![51820],
            mesh_cidr: "10.90.0.0/16; drop".into(),
        };
        let nft = nftables(&fw, "blok0");
        assert!(nft.contains("tcp dport { 22, 80, 443 } accept"));
        assert!(nft.contains("ip saddr 10.90.0.0/16 accept"));
    }

    #[test]
    fn caddy_config_answers_challenges_and_redirects() {
        use blok_cloud_core::types::{Challenge, Route};
        let edge = EdgeConfig {
            routes: vec![Route {
                host: "shop.example.com".into(),
                app: "app_shop".into(),
                upstreams: vec!["10.90.0.1:20001".into()],
                cert_id: Some("crt_1".into()),
                redirect_http: true,
            }],
            challenges: vec![Challenge {
                token: "abc".into(),
                key_authorization: "abc.t".into(),
            }],
            certs: vec![],
        };
        let cert = EdgeCert {
            id: "crt_1".into(),
            hostnames: vec!["shop.example.com".into()],
            chain_pem: "C".into(),
            key_pem: "K".into(),
        };
        let v = caddy_json(&edge, &[cert], "127.0.0.1:2019");
        let servers = &v["apps"]["http"]["servers"];
        let http = &servers["http"]["routes"];
        assert_eq!(
            http[0]["match"][0]["path"][0],
            "/.well-known/acme-challenge/abc"
        );
        assert_eq!(http[0]["handle"][0]["body"], "abc.t");
        assert_eq!(http[1]["handle"][0]["status_code"], 308);
        let https = &servers["https"]["routes"][0];
        assert_eq!(
            https["handle"][0]["upstreams"][0]["dial"],
            "10.90.0.1:20001"
        );
        assert_eq!(v["apps"]["tls"]["certificates"]["load_pem"][0]["key"], "K");
    }
}
