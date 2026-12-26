//! The edge's status: its routes and whether each upstream answers, its certificates and when
//! they expire, ACME, and the last file it refused. Studio shows it (`/__blok/api/edge`) under
//! `blokctl serve`; `blokctl edge` serves it on its admin port.

use std::time::Duration;

use chrono::Utc;
use serde_json::{Value, json};
use tokio::task::JoinSet;

use super::acme::directory;
use super::config::EdgePlan;
use super::runtime::{Edge, EdgeMode};

/// Longest wait to open a connection to an upstream while building the status.
const PROBE_TIMEOUT: Duration = Duration::from_millis(500);
/// A certificate this close to its end is flagged.
const EXPIRES_SOON_DAYS: i64 = 21;

impl Edge {
    /// The status document.
    pub async fn status(&self) -> Value {
        let (doc, upstreams) = self.snapshot();
        let reachable = probe_all(upstreams).await;
        fill_reachable(doc, &reachable)
    }

    /// Everything but the probes, under the lock; the upstreams to probe.
    fn snapshot(&self) -> (Value, Vec<String>) {
        let state = self.state();
        let plan = &state.plan;
        let (routes, upstreams) = self.routes_json(plan);
        let certificates = certs_json(plan);
        let acme = plan.acme.as_ref().map(|spec| {
            json!({
                "email": spec.email,
                "directory": directory(spec),
                "running": state.acme.is_ok(),
                "message": state.acme.as_ref().err(),
                "certificates": state
                    .acme_handle
                    .as_ref()
                    .map(super::acme::AcmeHandle::status)
                    .unwrap_or_default(),
            })
        });
        let doc = json!({
            "enabled": true,
            "mode": match self.mode { EdgeMode::Serve => "serve", EdgeMode::Standalone => "edge" },
            "config": self.source.as_ref().map(|p| p.display().to_string()),
            "loadedAt": state.loaded_at.to_rfc3339(),
            "lastError": state.last_error.as_ref().map(|(at, why)| json!({ "at": at.to_rfc3339(), "message": why })),
            "listen": {
                "https": plan.https.map(|a| a.to_string()),
                "http": plan.http.map(|a| a.to_string()),
                "admin": plan.admin.as_ref().map(ToString::to_string),
            },
            "behindProxy": plan.behind_proxy,
            "drainTimeoutMs": u64::try_from(plan.drain.as_millis()).unwrap_or(u64::MAX),
            "routes": routes,
            "certificates": certificates,
            "skippedCertificates": skipped_json(plan),
            "uncoveredHosts": plan.uncovered_hosts(),
            "acme": acme,
        });
        (doc, upstreams)
    }
}

impl Edge {
    /// What each upstream got (requests since the edge started and in flight now) and what each host
    /// was answered. Unlike [`Self::status`] it opens no connection, so it can be asked often.
    pub fn load(&self) -> Value {
        let upstreams: Vec<Value> = self
            .proxy
            .upstream_load()
            .into_iter()
            .map(
                |u| json!({ "address": u.address, "requests": u.requests, "inflight": u.inflight }),
            )
            .collect();
        let hosts: Vec<Value> = self
            .proxy
            .host_traffic()
            .into_iter()
            .map(|h| {
                json!({ "host": h.host, "requests": h.requests, "errors": h.errors, "timeMs": h.time_ms })
            })
            .collect();
        json!({ "upstreams": upstreams, "hosts": hosts })
    }

    /// Reads the file again now, for a writer that must know whether it is served
    /// ([`super::admin`]'s `POST /reload`).
    pub fn reload_now(&self) -> Result<Value, String> {
        let source = self.source.as_deref();
        self.reload(source.ok_or("this edge has no file to read")?)?;
        let state = self.state();
        Ok(json!({
            "loadedAt": state.loaded_at.to_rfc3339(),
            "skippedCertificates": skipped_json(&state.plan),
        }))
    }

    /// Each route with its upstreams; every upstream address, to probe.
    fn routes_json(&self, plan: &EdgePlan) -> (Vec<Value>, Vec<String>) {
        let mut upstreams = Vec::new();
        let routes = plan
            .routes
            .iter()
            .map(|route| {
                let ups: Vec<Value> = route
                    .upstreams
                    .iter()
                    .map(|u| {
                        let address = u.authority().to_string();
                        upstreams.push(address.clone());
                        json!({ "address": address, "resting": self.proxy.upstream_resting(u) })
                    })
                    .collect();
                json!({
                    "hosts": route.hosts,
                    "upstreams": ups,
                    "static": route.options.static_dir.as_ref().map(|d| d.display().to_string()),
                    "maxRequestBody": route.options.max_request_body,
                    "compress": route.options.compress,
                    "redirectHttp": route.options.redirect_http,
                    "retryForMs": u64::try_from(route.options.retry_for.as_millis()).unwrap_or(u64::MAX),
                })
            })
            .collect();
        (routes, upstreams)
    }
}

/// Each certificate with its hosts and expiry.
fn certs_json(plan: &EdgePlan) -> Vec<Value> {
    let now = Utc::now();
    plan.certs
        .iter()
        .map(|c| {
            let days = c.not_after.map(|t| (t - now).num_days());
            json!({
                "file": c.cert_file.display().to_string(),
                "hosts": c.entry.hosts,
                "notAfter": c.not_after.map(|t| t.to_rfc3339()),
                "daysLeft": days,
                "expiresSoon": days.is_some_and(|d| d < EXPIRES_SOON_DAYS),
            })
        })
        .collect()
}

/// Each certificate `skipBadCerts` left out, and why.
fn skipped_json(plan: &EdgePlan) -> Vec<Value> {
    plan.skipped_certs
        .iter()
        .map(|c| json!({ "file": c.cert_file.display().to_string(), "hosts": c.hosts, "message": c.why }))
        .collect()
}

/// Opens a connection to each upstream at once; which ones answered.
async fn probe_all(upstreams: Vec<String>) -> Vec<(String, bool)> {
    let mut probes = JoinSet::new();
    for address in upstreams {
        probes.spawn(async move {
            let connect = tokio::net::TcpStream::connect(address.clone());
            let up = matches!(
                tokio::time::timeout(PROBE_TIMEOUT, connect).await,
                Ok(Ok(_))
            );
            (address, up)
        });
    }
    let mut out = Vec::new();
    while let Some(done) = probes.join_next().await {
        if let Ok(result) = done {
            out.push(result);
        }
    }
    out
}

fn fill_reachable(mut doc: Value, reachable: &[(String, bool)]) -> Value {
    let routes = doc.get_mut("routes").and_then(Value::as_array_mut);
    for route in routes.into_iter().flatten() {
        let ups = route.get_mut("upstreams").and_then(Value::as_array_mut);
        for up in ups.into_iter().flatten() {
            let address = up.get("address").and_then(Value::as_str).map(str::to_owned);
            let answered = reachable
                .iter()
                .any(|(a, ok)| *ok && Some(a) == address.as_ref());
            if let Some(obj) = up.as_object_mut() {
                obj.insert("reachable".to_owned(), Value::Bool(answered));
            }
        }
    }
    doc
}

/// What the status endpoint answers when no edge runs in front of the app.
pub fn edge_off() -> Value {
    json!({
        "enabled": false,
        "message": "The edge is off: add an \"edge\" section to blok.json (domains, certs or acme) \
                    and blokctl serve listens on :443 and :80 in front of the app, or run several \
                    apps behind `blokctl edge --config edge.json`.",
    })
}
