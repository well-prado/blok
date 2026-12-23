//! The edge's configuration (plan P1-7): `blokctl edge --config edge.json` for several apps, or
//! the `"edge"` section of an app's `blok.json` in front of `blokctl serve`. Both become one
//! [`EdgePlan`]; a plan is only built from a file that passes every check, so a bad edit never
//! replaces the table that is serving.

use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;

use blok_router::{CertEntry, CertTable, Route, RouteOptions, RouteTable, Upstream};
use serde::Deserialize;

use super::certinfo;
use super::gates::GatePlan;

/// With a proxy in front, which has its own limit, a slow answer is not cut at the edge's.
const BEHIND_PROXY_RESPONSE_TIMEOUT: Duration = Duration::from_hours(1);

/// How long a stopping edge lets requests in flight finish when the file sets no `drainTimeout`.
pub const DEFAULT_DRAIN: Duration = Duration::from_secs(30);

/// `edge.json`, as written.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EdgeFile {
    #[serde(rename = "$schema", default)]
    pub schema: Option<String>,
    #[serde(default)]
    pub listen: Option<Listen>,
    /// Required, but may be empty: a host that serves no app yet answers 421 to every host.
    #[serde(default)]
    pub routes: Option<Vec<RouteSpec>>,
    #[serde(default)]
    pub certs: Vec<CertSpec>,
    /// Leaves out a certificate that fails its checks instead of refusing the file: on a host with
    /// many apps, one bad certificate must not freeze the others.
    #[serde(default)]
    pub skip_bad_certs: bool,
    #[serde(default)]
    pub acme: Option<AcmeSpec>,
    /// HTTP-01 answers for certificates something else is issuing (BLOK Cloud's control plane).
    #[serde(default)]
    pub challenges: Vec<ChallengeSpec>,
    #[serde(default)]
    pub drain_timeout: Option<String>,
    /// Longest wait for an app to start its answer (a minute when absent).
    #[serde(default)]
    pub response_timeout: Option<String>,
    #[serde(default)]
    pub trusted_proxies: Vec<String>,
    /// Addresses of the edge's own in front of app instances that may sleep: a host's agent opens
    /// and shuts them, and requests wait at a shut one.
    #[serde(default)]
    pub gates: Vec<GateSpec>,
}

/// One gate: where the instance's requests come, and where the instance listens.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GateSpec {
    pub listen: String,
    pub instance: String,
}

/// Where the edge listens. Absent: `https` on `0.0.0.0:443` and `http` on `0.0.0.0:80`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Listen {
    /// TLS listener (`host:port`).
    #[serde(default)]
    pub https: Option<String>,
    /// Plain listener: redirects to `https` when there is one, else proxies.
    #[serde(default)]
    pub http: Option<String>,
    /// Operator endpoint (`GET /status`, `GET /load`): `unix:<socket>`, or `host:port`, loopback
    /// unless `BLOK_EDGE_ADMIN_TOKEN` is set.
    #[serde(default)]
    pub admin: Option<String>,
}

/// One app: the hosts it answers and where its requests go.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RouteSpec {
    pub hosts: Vec<String>,
    /// An empty list, written out, is an app with nothing running: 503.
    #[serde(default)]
    pub upstreams: Option<Vec<String>>,
    #[serde(default, rename = "static")]
    pub static_files: Option<StaticSpec>,
    #[serde(default)]
    pub max_request_body: Option<u64>,
    #[serde(default)]
    pub compress: Option<bool>,
    #[serde(default)]
    pub redirect_http: Option<bool>,
    #[serde(default)]
    pub retry_for: Option<String>,
}

/// One pending HTTP-01 challenge and its answer.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChallengeSpec {
    pub token: String,
    pub key_authorization: String,
}

/// Files served from a folder before the upstreams.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StaticSpec {
    pub dir: String,
}

/// A certificate from files; `hosts` defaults to the certificate's own DNS names.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CertSpec {
    pub cert: String,
    pub key: String,
    #[serde(default)]
    pub hosts: Option<Vec<String>>,
}

/// Certificates from an ACME CA (P1-4).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AcmeSpec {
    pub email: String,
    #[serde(default)]
    pub directory: Option<String>,
    #[serde(default)]
    pub storage: Option<String>,
    #[serde(default)]
    pub ca_roots: Option<String>,
}

/// The `"edge"` section of `blok.json`: the app's own domains in front of `blokctl serve`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectEdge {
    #[serde(default)]
    pub domains: Vec<String>,
    /// The app runs behind a proxy that terminates TLS (BLOK Cloud, a load balancer): the edge
    /// takes `serve`'s own address, over plain HTTP, for every host.
    #[serde(default)]
    pub behind_proxy: bool,
    #[serde(default)]
    pub listen: Option<String>,
    #[serde(default)]
    pub https_port: Option<u16>,
    #[serde(default)]
    pub http_port: Option<u16>,
    #[serde(default)]
    pub certs: Vec<CertSpec>,
    #[serde(default)]
    pub acme: Option<AcmeSpec>,
    #[serde(default, rename = "static")]
    pub static_files: Option<StaticSpec>,
    #[serde(default)]
    pub max_request_body: Option<u64>,
    #[serde(default)]
    pub compress: Option<bool>,
    #[serde(default)]
    pub drain_timeout: Option<String>,
}

/// Let's Encrypt's production directory, used when `acme.directory` is absent.
pub const LETS_ENCRYPT: &str = "https://acme-v02.api.letsencrypt.org/directory";

/// A checked certificate with what the status page shows about it.
#[derive(Debug, Clone)]
pub struct CertPlan {
    pub cert_file: PathBuf,
    pub entry: CertEntry,
    pub not_after: Option<chrono::DateTime<chrono::Utc>>,
}

/// A certificate `skipBadCerts` left out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedCert {
    pub cert_file: PathBuf,
    pub hosts: Vec<String>,
    pub why: String,
}

/// A checked route.
#[derive(Debug, Clone)]
pub struct RoutePlan {
    pub hosts: Vec<String>,
    pub upstreams: Vec<Upstream>,
    pub options: RouteOptions,
}

impl RoutePlan {
    /// The route the proxy serves; [`plan_route`] made sure an empty one was meant.
    fn build(&self) -> Route {
        Route::new(self.upstreams.clone(), self.options.clone())
            .unwrap_or_else(|_| Route::without_upstreams(self.options.clone()))
    }
}

/// Where the operator endpoint listens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdminAddr {
    Tcp(SocketAddr),
    /// A socket only its owner can open (`0600`), for a machine where others can dial loopback.
    Unix(PathBuf),
}

impl std::fmt::Display for AdminAddr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Tcp(addr) => addr.fmt(f),
            Self::Unix(path) => write!(f, "unix:{}", path.display()),
        }
    }
}

fn admin_addr(raw: &str, base: &Path) -> Result<AdminAddr, String> {
    match raw.strip_prefix("unix:") {
        Some("") => Err("listen.admin: unix: needs the socket's path".to_owned()),
        Some(_) if cfg!(not(unix)) => {
            Err("listen.admin: unix: sockets need Linux or macOS; use 127.0.0.1:<port>".to_owned())
        }
        Some(path) => Ok(AdminAddr::Unix(base.join(path))),
        None => raw
            .parse()
            .map(AdminAddr::Tcp)
            .map_err(|_| format!("listen.admin: {raw:?} is not host:port or unix:<socket>")),
    }
}

/// Everything an edge serves, checked: listeners, routes, certificates and ACME.
#[derive(Debug, Clone)]
pub struct EdgePlan {
    pub https: Option<SocketAddr>,
    pub http: Option<SocketAddr>,
    pub admin: Option<AdminAddr>,
    pub routes: Vec<RoutePlan>,
    /// The app is behind a proxy that terminates TLS: `routes` is one route, for every host.
    pub behind_proxy: bool,
    pub certs: Vec<CertPlan>,
    pub skipped_certs: Vec<SkippedCert>,
    pub acme: Option<AcmeSpec>,
    pub challenges: Vec<ChallengeSpec>,
    pub drain: Duration,
    /// `None`: the proxy's own default.
    pub response_timeout: Option<Duration>,
    pub trusted_proxies: Vec<IpAddr>,
    pub gates: Vec<GatePlan>,
}

impl EdgePlan {
    /// The route table the proxy serves.
    pub fn route_table(&self) -> Result<RouteTable, String> {
        let mut table = RouteTable::new();
        if self.behind_proxy {
            return Ok(self
                .routes
                .iter()
                .fold(table, |table, route| table.with_fallback(route.build())));
        }
        for route in &self.routes {
            for host in &route.hosts {
                table = table
                    .with_route(host, route.build())
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(table)
    }

    /// The SNI table the TLS listener serves.
    pub fn cert_table(&self) -> Result<CertTable, String> {
        CertTable::from_entries(&self.file_entries()).map_err(|e| format!("certificates: {e}"))
    }

    /// The file certificates, as the SNI table (or the ACME manager) takes them.
    pub fn file_entries(&self) -> Vec<CertEntry> {
        self.certs.iter().map(|c| c.entry.clone()).collect()
    }

    /// Routed hosts no certificate covers (ACME, when it is wired in, would issue them).
    pub fn uncovered_hosts(&self) -> Vec<String> {
        if self.https.is_none() {
            return Vec::new();
        }
        self.routes
            .iter()
            .flat_map(|r| r.hosts.iter())
            .filter(|h| !covered(&self.certs, h))
            .cloned()
            .collect()
    }
}

/// Whether one of `certs` is served for `host`.
fn covered(certs: &[CertPlan], host: &str) -> bool {
    certs.iter().any(|c| {
        c.entry.hosts.iter().any(|name| {
            name.eq_ignore_ascii_case(host)
                || name.strip_prefix("*.").is_some_and(|parent| {
                    host.split_once('.')
                        .is_some_and(|(_, rest)| rest.eq_ignore_ascii_case(parent))
                })
        })
    })
}

/// Reads and checks `edge.json`; relative paths in it are relative to its folder.
pub fn load_edge_file(path: &Path) -> Result<EdgePlan, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let file: EdgeFile =
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let base = path.parent().unwrap_or(Path::new("."));
    plan_edge_file(&file, base)
}

/// Checks an [`EdgeFile`] whose relative paths start at `base`.
pub fn plan_edge_file(file: &EdgeFile, base: &Path) -> Result<EdgePlan, String> {
    let listen = file.listen.clone().unwrap_or_else(|| Listen {
        https: Some("0.0.0.0:443".to_owned()),
        http: Some("0.0.0.0:80".to_owned()),
        admin: None,
    });
    let addr = |what: &str, raw: &Option<String>| -> Result<Option<SocketAddr>, String> {
        raw.as_deref()
            .map(|r| {
                r.parse()
                    .map_err(|_| format!("listen.{what}: {r:?} is not host:port"))
            })
            .transpose()
    };
    let (https, http) = (addr("https", &listen.https)?, addr("http", &listen.http)?);
    let admin = listen
        .admin
        .as_deref()
        .map(|raw| admin_addr(raw, base))
        .transpose()?;
    if https.is_none() && http.is_none() {
        return Err("listen: set https, http or both".to_owned());
    }
    let Some(routes) = &file.routes else {
        return Err("routes: list the apps the edge serves".to_owned());
    };
    let mut routes = routes
        .iter()
        .enumerate()
        .map(|(i, r)| plan_route(r, base).map_err(|e| format!("routes[{i}]: {e}")))
        .collect::<Result<Vec<_>, _>>()?;
    let (certs, skipped_certs) = if file.skip_bad_certs {
        let (certs, skipped) = usable_certs(&file.certs, base);
        // A host whose certificate was left out is served on the plain port, not sent to a
        // handshake that fails.
        for route in &mut routes {
            route.options.redirect_http &= route.hosts.iter().all(|h| covered(&certs, h));
        }
        (certs, skipped)
    } else {
        (plan_certs(&file.certs, base)?, Vec::new())
    };
    let plan = EdgePlan {
        https,
        http,
        admin,
        routes,
        behind_proxy: false,
        certs,
        skipped_certs,
        acme: check_acme(file.acme.as_ref())?,
        challenges: file.challenges.clone(),
        drain: drain(file.drain_timeout.as_deref())?,
        response_timeout: duration("responseTimeout", file.response_timeout.as_deref())?,
        trusted_proxies: trusted(&file.trusted_proxies)?,
        gates: plan_gates(&file.gates)?,
    };
    check_tls_parts(&plan)?;
    Ok(plan)
}

/// Checks `blok.json`'s `"edge"` for an app listening on `upstream`; relative paths start at
/// the project's folder.
pub fn plan_project_edge(
    raw: &serde_json::Value,
    project_dir: &Path,
    upstream: &str,
) -> Result<EdgePlan, String> {
    let edge: ProjectEdge =
        serde_json::from_value(raw.clone()).map_err(|e| format!("blok.json edge: {e}"))?;
    if edge.behind_proxy {
        return plan_behind_proxy(&edge, project_dir, upstream).map_err(|e| format!("edge: {e}"));
    }
    let host = edge.listen.as_deref().unwrap_or("0.0.0.0");
    let at = |port: u16| match host.parse::<IpAddr>() {
        Ok(ip) => Ok(SocketAddr::new(ip, port)),
        Err(_) => Err(format!("edge.listen: {host:?} is not an IP address")),
    };
    if edge.domains.is_empty() {
        return Err("edge.domains: list the hostnames the app answers".to_owned());
    }
    let route = RouteSpec {
        hosts: edge.domains.clone(),
        upstreams: Some(vec![upstream.to_owned()]),
        static_files: edge.static_files.clone(),
        max_request_body: edge.max_request_body,
        compress: edge.compress,
        redirect_http: None,
        retry_for: None,
    };
    let plan = EdgePlan {
        https: Some(at(edge.https_port.unwrap_or(443))?),
        http: Some(at(edge.http_port.unwrap_or(80))?),
        admin: None,
        behind_proxy: false,
        routes: vec![plan_route(&route, project_dir).map_err(|e| format!("edge: {e}"))?],
        certs: plan_certs(&edge.certs, project_dir).map_err(|e| format!("edge.{e}"))?,
        skipped_certs: Vec::new(),
        acme: check_acme(edge.acme.as_ref()).map_err(|e| format!("edge.{e}"))?,
        challenges: Vec::new(),
        drain: drain(edge.drain_timeout.as_deref()).map_err(|e| format!("edge.{e}"))?,
        response_timeout: None,
        trusted_proxies: Vec::new(),
        gates: Vec::new(),
    };
    check_tls_parts(&plan).map_err(|e| format!("edge: {e}"))?;
    Ok(plan)
}

/// The plan of `"behindProxy": true`. Its listener is `serve`'s own address, set when it starts.
fn plan_behind_proxy(edge: &ProjectEdge, base: &Path, upstream: &str) -> Result<EdgePlan, String> {
    let tls = !edge.certs.is_empty() || edge.acme.is_some() || edge.https_port.is_some();
    let own = edge.listen.is_some() || edge.http_port.is_some() || !edge.domains.is_empty();
    if tls || own {
        return Err(
            "behindProxy: the proxy in front has the domains and certificates, and the edge \
             listens where serve does; remove domains, certs, acme, listen, httpsPort and httpPort"
                .to_owned(),
        );
    }
    let route = RoutePlan {
        hosts: Vec::new(),
        upstreams: vec![Upstream::parse(upstream).map_err(|e| e.to_string())?],
        options: route_options(
            edge.static_files.as_ref(),
            edge.max_request_body,
            edge.compress,
            base,
        )?,
    };
    Ok(EdgePlan {
        https: None,
        http: None,
        admin: None,
        routes: vec![route],
        behind_proxy: true,
        certs: Vec::new(),
        skipped_certs: Vec::new(),
        acme: None,
        challenges: Vec::new(),
        drain: drain(edge.drain_timeout.as_deref())?,
        response_timeout: Some(BEHIND_PROXY_RESPONSE_TIMEOUT),
        trusted_proxies: Vec::new(),
        gates: Vec::new(),
    })
}

fn plan_gates(specs: &[GateSpec]) -> Result<Vec<GatePlan>, String> {
    let mut plans: Vec<GatePlan> = Vec::new();
    for (i, spec) in specs.iter().enumerate() {
        let bad = |why: String| format!("gates[{i}]: {why}");
        let listen = spec
            .listen
            .parse()
            .map_err(|_| bad(format!("listen: {:?} is not host:port", spec.listen)))?;
        if plans.iter().any(|p| p.listen == listen) {
            return Err(bad(format!("two gates listen on {listen}")));
        }
        let instance = Upstream::parse(&spec.instance).map_err(|e| bad(e.to_string()))?;
        plans.push(GatePlan { listen, instance });
    }
    Ok(plans)
}

fn route_options(
    files: Option<&StaticSpec>,
    max_request_body: Option<u64>,
    compress: Option<bool>,
    base: &Path,
) -> Result<RouteOptions, String> {
    let static_dir = files.map(|s| base.join(&s.dir));
    if let Some(dir) = static_dir.as_ref().filter(|dir| !dir.is_dir()) {
        return Err(format!("static.dir: {} is not a folder", dir.display()));
    }
    Ok(RouteOptions {
        max_request_body,
        static_dir,
        compress: compress.unwrap_or(true),
        ..RouteOptions::default()
    })
}

fn plan_route(spec: &RouteSpec, base: &Path) -> Result<RoutePlan, String> {
    if spec.hosts.is_empty() {
        return Err("hosts: a route needs at least one hostname".to_owned());
    }
    for host in &spec.hosts {
        check_domain(host)?;
    }
    let upstreams = spec
        .upstreams
        .iter()
        .flatten()
        .map(|u| Upstream::parse(u).map_err(|e| e.to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    let mut options = route_options(
        spec.static_files.as_ref(),
        spec.max_request_body,
        spec.compress,
        base,
    )?;
    options.redirect_http = spec.redirect_http.unwrap_or(true);
    options.retry_for = duration("retryFor", spec.retry_for.as_deref())?.unwrap_or_default();
    if spec.upstreams.is_none() && options.static_dir.is_none() {
        return Err(
            "upstreams: a route needs an upstream or a static folder (write an empty list for an \
             app with nothing running)"
                .to_owned(),
        );
    }
    Ok(RoutePlan {
        hosts: spec.hosts.iter().map(|h| h.to_ascii_lowercase()).collect(),
        upstreams,
        options,
    })
}

/// A hostname a route can answer: labels of letters, digits and `-`, 253 characters at most.
pub fn check_domain(host: &str) -> Result<(), String> {
    let bad = |why: &str| Err(format!("{host:?} is not a hostname: {why}"));
    let name = host.strip_suffix('.').unwrap_or(host);
    if name.is_empty() || name.len() > 253 {
        return bad("empty or longer than 253 characters");
    }
    if name.contains(':') || name.contains('/') {
        return bad("write the name alone, without a scheme, port or path");
    }
    for label in name.split('.') {
        let ok_chars = label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-');
        if label.is_empty() || label.len() > 63 || !ok_chars {
            return bad("each label is 1 to 63 letters, digits or '-'");
        }
        if label.starts_with('-') || label.ends_with('-') {
            return bad("a label cannot start or end with '-'");
        }
    }
    Ok(())
}

fn plan_certs(specs: &[CertSpec], base: &Path) -> Result<Vec<CertPlan>, String> {
    let plans = specs
        .iter()
        .enumerate()
        .map(|(i, spec)| plan_cert(spec, base).map_err(|e| format!("certs[{i}]: {e}")))
        .collect::<Result<Vec<_>, _>>()?;
    let entries: Vec<CertEntry> = plans.iter().map(|c| c.entry.clone()).collect();
    CertTable::from_entries(&entries).map_err(|e| format!("certs: {e}"))?;
    Ok(plans)
}

/// The certificates of `specs` that pass every check, and why each other one did not. Two for one
/// host: the one that expires last serves it.
fn usable_certs(specs: &[CertSpec], base: &Path) -> (Vec<CertPlan>, Vec<SkippedCert>) {
    let (mut certs, mut skipped) = (Vec::new(), Vec::new());
    for spec in specs {
        match plan_cert(spec, base) {
            Ok(cert) => certs.push(cert),
            Err(why) => skipped.push(SkippedCert {
                cert_file: base.join(&spec.cert),
                hosts: spec.hosts.clone().unwrap_or_default(),
                why,
            }),
        }
    }
    certs.sort_by_key(|c| std::cmp::Reverse(c.not_after));
    let mut taken = std::collections::HashSet::new();
    for cert in &mut certs {
        cert.entry
            .hosts
            .retain(|h| taken.insert(h.trim_end_matches('.').to_ascii_lowercase()));
    }
    certs.retain(|c| !c.entry.hosts.is_empty());
    (certs, skipped)
}

fn plan_cert(spec: &CertSpec, base: &Path) -> Result<CertPlan, String> {
    let (cert_file, key_file) = (base.join(&spec.cert), base.join(&spec.key));
    let pem = std::fs::read(&cert_file)
        .map_err(|e| format!("cannot read {}: {e}", cert_file.display()))?;
    let leaf = certinfo::first_cert_der(&pem)
        .ok_or_else(|| format!("{} holds no PEM certificate", cert_file.display()))?;
    let info = certinfo::parse(&leaf)
        .ok_or_else(|| format!("{}: the certificate does not parse", cert_file.display()))?;
    let hosts = match &spec.hosts {
        Some(hosts) => hosts.clone(),
        None if info.dns_names.is_empty() => {
            return Err(format!(
                "{} names no DNS host: list its hosts",
                cert_file.display()
            ));
        }
        None => info.dns_names.clone(),
    };
    let entry = CertEntry::from_files(hosts, &cert_file, &key_file).map_err(|e| e.to_string())?;
    CertTable::new()
        .with_cert(&entry)
        .map_err(|e| format!("{}: {e}", cert_file.display()))?;
    Ok(CertPlan {
        cert_file,
        entry,
        not_after: info.not_after,
    })
}

fn check_acme(acme: Option<&AcmeSpec>) -> Result<Option<AcmeSpec>, String> {
    let Some(acme) = acme else {
        return Ok(None);
    };
    let email_ok = acme.email.split_once('@').is_some_and(|(local, domain)| {
        !local.is_empty()
            && domain.contains('.')
            && !domain.starts_with('.')
            && !domain.ends_with('.')
            && !acme.email.contains(char::is_whitespace)
            && !domain.contains('@')
    });
    if !email_ok {
        return Err(format!(
            "acme.email: {:?} is not an email address",
            acme.email
        ));
    }
    if let Some(dir) = &acme.directory
        && !dir.starts_with("https://")
        && !dir.starts_with("http://127.0.0.1")
        && !dir.starts_with("http://localhost")
    {
        return Err(format!(
            "acme.directory: {dir:?} must be an https:// URL (http only on localhost, for a test CA)"
        ));
    }
    Ok(Some(acme.clone()))
}

fn check_tls_parts(plan: &EdgePlan) -> Result<(), String> {
    let tls_wanted = !plan.certs.is_empty() || plan.acme.is_some();
    if tls_wanted && plan.https.is_none() {
        return Err("certs and acme need an https listener".to_owned());
    }
    if plan.acme.is_some() && plan.http.is_none() {
        return Err("acme answers its HTTP-01 challenges on the http listener: set one".to_owned());
    }
    if plan.acme.is_some() && !plan.challenges.is_empty() {
        return Err("challenges: acme answers its own; set one of the two".to_owned());
    }
    Ok(())
}

fn drain(raw: Option<&str>) -> Result<Duration, String> {
    Ok(duration("drainTimeout", raw)?.unwrap_or(DEFAULT_DRAIN))
}

fn duration(what: &str, raw: Option<&str>) -> Result<Option<Duration>, String> {
    raw.map(|raw| {
        blok_domain::parse_duration_ms(raw)
            .map(Duration::from_millis)
            .map_err(|e| format!("{what}: {e}"))
    })
    .transpose()
}

fn trusted(raw: &[String]) -> Result<Vec<IpAddr>, String> {
    raw.iter()
        .map(|ip| {
            ip.parse()
                .map_err(|_| format!("trustedProxies: {ip:?} is not an IP address"))
        })
        .collect()
}
