//! Golden tests: each renderer's whole output for the `docs/hosts.md` example.

use super::*;
use crate::types::{CertRef, InstanceTarget, WireguardPeer};

fn wg() -> WireguardConfig {
    WireguardConfig {
        address: "10.90.0.1/32".into(),
        listen_port: 51820,
        peers: vec![WireguardPeer {
            host_id: "hst_7a2".into(),
            public_key: "aGVsbG8+/=".into(),
            endpoint: "203.0.113.11:51820".into(),
            allowed_ips: vec!["10.90.0.2/32".into(), "fd00::2/128".into()],
        }],
    }
}

#[test]
fn wireguard_golden() -> Result<(), RenderError> {
    let text = wireguard_conf(&wg(), "/var/lib/blok-agent/wg.key")?;
    assert_eq!(
        text,
        "# Written by blokctl agent from the control plane's HostConfig. Do not edit.\n\
         [Interface]\nAddress = 10.90.0.1/32\nListenPort = 51820\n\
         PostUp = wg set %i private-key /var/lib/blok-agent/wg.key\n\
         \n[Peer]\n# hst_7a2\nPublicKey = aGVsbG8+/=\nEndpoint = 203.0.113.11:51820\n\
         AllowedIPs = 10.90.0.2/32, fd00::2/128\nPersistentKeepalive = 25\n"
    );
    Ok(())
}

#[test]
fn wireguard_refuses_a_value_that_adds_a_line() {
    let mut bad = wg();
    bad.peers[0].endpoint = "1.2.3.4:1\nPostUp = reboot".into();
    assert_eq!(
        wireguard_conf(&bad, "/k").map_err(|e| e.what),
        Err("peer endpoint")
    );
    assert!(wireguard_conf(&wg(), "/k; reboot").is_err());
}

#[test]
fn nftables_golden() -> Result<(), RenderError> {
    let fw = FirewallConfig {
        public_tcp: vec![22, 80, 443],
        public_udp: vec![51820],
        mesh_cidr: "10.90.0.0/16".into(),
    };
    assert_eq!(
        nftables(&fw)?,
        "# Written by blokctl agent from the control plane's HostConfig. Do not edit.\n\
         table inet blok\ndelete table inet blok\ntable inet blok {\n  chain input {\n\
         \x20   type filter hook input priority 0; policy drop;\n\
         \x20   iif \"lo\" accept\n\
         \x20   ct state established,related accept\n\
         \x20   ct state invalid drop\n\
         \x20   meta l4proto { icmp, ipv6-icmp } accept\n\
         \x20   tcp dport { 22, 80, 443 } accept\n\
         \x20   udp dport { 51820 } accept\n\
         \x20   ip saddr 10.90.0.0/16 accept\n\
         \x20   iifname \"blksb*\" tcp dport 9180 accept\n  }\n\
         \x20 chain forward {\n    type filter hook forward priority 0; policy accept;\n\
         \x20   ct state established,related accept\n\
         \x20   ip daddr { 169.254.0.0/16, 168.63.129.16 } meta l4proto { tcp, udp } th dport 53 accept\n\
         \x20   ip daddr { 169.254.0.0/16, 168.63.129.16 } reject\n\
         \x20   ip6 daddr fd00:ec2::254 reject\n\
         \x20   iifname != \"blok0\" ip daddr 10.91.0.0/16 reject\n\
         \x20   iifname != \"blok0\" ip daddr 10.90.0.0/16 reject\n  }\n}\n"
    );
    let v6 = FirewallConfig {
        public_tcp: vec![],
        public_udp: vec![],
        mesh_cidr: "fd00::/64".into(),
    };
    let text = nftables(&v6)?;
    assert!(text.contains("    ip6 saddr fd00::/64 accept\n"));
    assert!(!text.contains("dport {"), "no public port, no rule for one");
    let bad = FirewallConfig {
        mesh_cidr: "0.0.0.0/0 accept; flush".into(),
        ..v6
    };
    assert!(nftables(&bad).is_err());
    Ok(())
}

fn instance() -> InstanceSpec {
    InstanceSpec {
        id: "ins_9f2".into(),
        app: "app_shop".into(),
        release: "rel_12".into(),
        image: "registry.example/apps/shop@sha256:4f".into(),
        port: 20001,
        cpu: 0.5,
        mem_mb: 512,
        health_path: "/ready".into(),
        state: InstanceTarget::Running,
        env_version: 3,
        sleep: None,
    }
}

#[test]
fn quadlet_golden() -> Result<(), RenderError> {
    assert_eq!(
        quadlet(
            &instance(),
            "10.90.0.1",
            "/run/blok-agent/env/ins_9f2.env",
            "/var/lib/blok-agent/logs/live/app_shop/ins_9f2.log",
            None
        )?,
        "# Written by blokctl agent from the control plane's HostConfig. Do not edit.\n\
         [Unit]\nDescription=BLOK app app_shop instance ins_9f2 (rel_12)\nStartLimitIntervalSec=0\n\n\
         [Container]\nContainerName=blok-ins_9f2\nImage=registry.example/apps/shop@sha256:4f\n\
         Network=blok-p20001\nPublishPort=10.90.0.1:20001:20001\n\
         UserNS=auto:size=65536\nEnvironment=PORT=20001\nEnvironmentFile=/run/blok-agent/env/ins_9f2.env\n\
         Label=blok.instance=ins_9f2\nLabel=blok.app=app_shop\nLabel=blok.release=rel_12\n\
         PodmanArgs=--cpus=0.5 --memory=512m --image-volume=tmpfs\n\
         PodmanArgs=--log-driver=k8s-file --log-opt=max-size=20mb --log-opt=path=/var/lib/blok-agent/logs/live/app_shop/ins_9f2.log\n\
         ReadOnly=true\nTmpfs=/tmp\nDropCapability=ALL\nNoNewPrivileges=true\n\n\
         [Service]\nRestart=always\nRestartSec=2\nTimeoutStopSec=40\n\n\
         [Install]\nWantedBy=multi-user.target\n"
    );
    Ok(())
}

#[test]
fn quadlet_refuses_bad_values() {
    let mut bad = instance();
    bad.image = "x\nExec=reboot".into();
    assert!(quadlet(&bad, "10.90.0.1", "/e", "/l/a.log", None).is_err());
    let mut bad = instance();
    bad.cpu = f64::NAN;
    assert!(quadlet(&bad, "10.90.0.1", "/e", "/l/a.log", None).is_err());
    let mut bad = instance();
    bad.mem_mb = 0;
    assert!(quadlet(&bad, "10.90.0.1", "/e", "/l/a.log", None).is_err());
    let mut bad = instance();
    bad.id = "../x".into();
    assert!(quadlet(&bad, "10.90.0.1", "/e", "/l/a.log", None).is_err());
    assert!(quadlet(&instance(), "10.90.0.1", "/e/%h", "/l/a.log", None).is_err());
    assert!(quadlet(&instance(), "10.90.0.1", "/e", "/l/a.log --x", None).is_err());
    assert!(quadlet(&instance(), "0.0.0.0:80\nExec=x", "/e", "/l/a.log", None).is_err());
}

#[test]
fn every_port_of_a_host_has_its_own_subnet() {
    assert_eq!(app_subnet(20_001), "10.91.56.132/30");
    let all: std::collections::BTreeSet<String> = (20_000..30_000).map(app_subnet).collect();
    assert_eq!(all.len(), 10_000);
}

fn edge() -> EdgeConfig {
    EdgeConfig {
        routes: vec![
            Route {
                host: "shop.example.com".into(),
                app: "app_shop".into(),
                upstreams: vec!["10.90.0.1:20001".into(), "10.90.0.2:20001".into()],
                cert_id: Some("crt_1".into()),
                redirect_http: true,
            },
            Route {
                host: "api.example.com".into(),
                app: "app_api".into(),
                upstreams: vec!["10.90.0.2:20002".into()],
                cert_id: Some("crt_missing".into()),
                redirect_http: true,
            },
        ],
        challenges: vec![Challenge {
            token: "abc".into(),
            key_authorization: "abc.thumb".into(),
        }],
        certs: vec![CertRef {
            id: "crt_1".into(),
            hostnames: vec!["shop.example.com".into()],
            version: 1,
        }],
    }
}

fn proxy(host: &str, dials: &[&str]) -> Value {
    let upstreams: Vec<Value> = dials.iter().map(|d| json!({ "dial": d })).collect();
    json!({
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
    })
}

const CHAIN: &str = "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n";
const KEY: &str = "-----BEGIN PRIVATE KEY-----\nBBBB\n-----END PRIVATE KEY-----\n";

#[test]
fn a_bad_certificate_is_refused_without_naming_its_text() {
    let secret = "-----BEGIN PRIVATE KEY-----\n{env.SECRET}\n";
    let pems = BTreeMap::from([("crt_1".to_owned(), (CHAIN.to_owned(), secret.to_owned()))]);
    let err = caddy_json(&edge(), &pems, CADDY_ADMIN).err();
    assert_eq!(
        err.map(|e| e.to_string()).as_deref(),
        Some("invalid certificate key: \"not PEM text\"")
    );
}

#[test]
fn caddy_golden() -> Result<(), RenderError> {
    let files = BTreeMap::from([("crt_1".to_owned(), (CHAIN.to_owned(), KEY.to_owned()))]);
    let shop = proxy("shop.example.com", &["10.90.0.1:20001", "10.90.0.2:20001"]);
    let api = proxy("api.example.com", &["10.90.0.2:20002"]);
    let expected = json!({
        "admin": {
            "listen": "unix//var/lib/caddy/admin.sock",
            "origins": ["localhost"],
            "config": { "persist": false }
        },
        "apps": {
            "http": { "servers": {
                "blok_https": {
                    "@id": "blok",
                    "listen": [":443"],
                    "routes": [shop, api],
                    "tls_connection_policies": [{}],
                    "automatic_https": { "disable": true }
                },
                "blok_http": {
                    "listen": [":80"],
                    "routes": [
                        {
                            "match": [{ "path": ["/.well-known/acme-challenge/abc"] }],
                            "handle": [{
                                "handler": "static_response",
                                "status_code": 200,
                                "headers": { "Content-Type": ["text/plain"] },
                                "body": "abc.thumb"
                            }],
                            "terminal": true
                        },
                        {
                            "match": [{ "host": ["shop.example.com"] }],
                            "handle": [{
                                "handler": "static_response",
                                "status_code": 308,
                                "headers": { "Location": ["https://{http.request.host}{http.request.uri}"] }
                            }],
                            "terminal": true
                        },
                        api
                    ],
                    "automatic_https": { "disable": true }
                }
            }},
            "tls": { "certificates": { "load_pem": [{
                "certificate": CHAIN,
                "key": KEY,
                "tags": ["crt_1"]
            }]}}
        }
    });
    assert_eq!(caddy_json(&edge(), &files, CADDY_ADMIN)?, expected);
    Ok(())
}

#[test]
fn caddy_refuses_placeholders_and_bad_hosts() {
    let mut bad = edge();
    bad.challenges[0].key_authorization = "{env.SECRET}".into();
    assert!(caddy_json(&bad, &BTreeMap::new(), CADDY_ADMIN).is_err());
    let mut bad = edge();
    bad.routes[0].upstreams[0] = "{http.request.host}:80".into();
    assert!(caddy_json(&bad, &BTreeMap::new(), CADDY_ADMIN).is_err());
    let mut bad = edge();
    bad.routes[0].host = "a b".into();
    assert!(caddy_json(&bad, &BTreeMap::new(), CADDY_ADMIN).is_err());
}

#[test]
fn an_empty_edge_still_answers_on_both_ports() -> Result<(), RenderError> {
    let v = caddy_json(&EdgeConfig::default(), &BTreeMap::new(), CADDY_ADMIN)?;
    assert_eq!(
        v["apps"]["http"]["servers"]["blok_http"]["routes"],
        json!([])
    );
    assert_eq!(v["apps"]["tls"]["certificates"]["load_pem"], json!([]));
    Ok(())
}

#[test]
fn job_args_golden() {
    let job = JobSpec {
        id: "job_1".into(),
        app: "ca-shop".into(),
        image: "apps/shop@sha256:4f".into(),
        argv: ["blokctl", "run", "--input", "{\"a b\": 1}"]
            .map(str::to_owned)
            .to_vec(),
        cpu: 0.5,
        mem_mb: 512,
        timeout_secs: 1800,
    };
    let env = "/run/blok-agent/jobs/job_1.env";
    let args = job_args(&job, "sha256:4f", env).expect("valid");
    assert_eq!(
        args.join(" "),
        "run --detach --quiet --name=blok-job_1 --network=blok-job_1 --label=blok.job=job_1 \
         --label=blok.app=ca-shop --env-file=/run/blok-agent/jobs/job_1.env --timeout=1800 \
         --cpus=0.5 --memory=512m --log-driver=k8s-file --log-opt=max-size=10mb --userns=auto:size=65536 \
         --ulimit=fsize=1073741824:1073741824 --image-volume=tmpfs --tmpfs=/tmp --cap-drop=ALL \
         --security-opt=no-new-privileges --entrypoint=[\"blokctl\"] sha256:4f run --input {\"a b\": 1}"
    );
    assert!(job_args(&job, "--privileged", env).is_err());
    let no_command = JobSpec {
        argv: Vec::new(),
        ..job.clone()
    };
    assert!(job_args(&no_command, "sha256:4f", env).is_err());
    let no_limit = JobSpec { mem_mb: 0, ..job };
    assert!(job_args(&no_limit, "sha256:4f", env).is_err());
}

/// A job's subnet is none of the ones the instances' ports (20,000 to 29,999) take.
#[test]
fn job_subnets_are_apart_from_the_instances() {
    let of_ports: std::collections::BTreeSet<String> = (20_000..30_000).map(app_subnet).collect();
    let of_jobs: std::collections::BTreeSet<String> = (0..JOB_SLOTS).map(job_subnet).collect();
    assert_eq!(of_jobs.len(), usize::from(JOB_SLOTS));
    assert!(of_jobs.is_disjoint(&of_ports));
}

/// One that may sleep: its own runtime and log, no published port, and exit code 0 is a freeze.
#[test]
fn a_sleeper_has_its_own_runtime_and_no_port() -> Result<(), RenderError> {
    let sleeper = Sleeper {
        runtime: "/var/lib/blok-agent/frozen/ins_9f2/runsc",
    };
    let unit = quadlet(&instance(), "10.90.0.1", "/e", "/l/a.log", Some(&sleeper))?;
    assert!(!unit.contains("PublishPort"), "{unit}");
    assert!(
        unit.contains("PodmanArgs=--runtime=/var/lib/blok-agent/frozen/ins_9f2/runsc --mac-address=02:62:6c:6b:4e:21\n"),
        "{unit}"
    );
    assert!(unit.contains("--log-opt=path=/l/a.log\nReadOnly=true\n"));
    assert!(unit.contains("Restart=on-failure\n"));
    assert_eq!(app_address(20001), "10.91.56.134");
    assert_eq!(app_subnet(20001), "10.91.56.132/30");
    Ok(())
}
