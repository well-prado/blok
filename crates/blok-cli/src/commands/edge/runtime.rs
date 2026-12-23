//! A running edge: the proxy and its SNI table, the plan they were built from, its listeners and
//! the file watch that swaps both tables when the file changes.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use blok_router::acme::{ChallengeStore as _, MemoryChallenges};
use blok_router::{Proxy, ProxyConfig, TlsCerts};
use chrono::{DateTime, Utc};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::acme::{AcmeHandle, start_acme};
use super::config::{EdgePlan, load_edge_file};
use super::gates::Gates;

/// Where the plan came from, for the status page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeMode {
    /// `blokctl serve` with `"edge"` in `blok.json`.
    Serve,
    /// `blokctl edge --config <file>`.
    Standalone,
}

/// What the edge serves now, and what happened to the last file it read.
#[derive(Debug)]
pub(crate) struct EdgeState {
    pub plan: EdgePlan,
    pub loaded_at: DateTime<Utc>,
    pub last_error: Option<(DateTime<Utc>, String)>,
    pub acme: Result<(), String>,
    /// Keeps the ACME manager running while the plan that started it serves.
    pub(crate) acme_handle: Option<AcmeHandle>,
}

/// One edge: cheap to share, every listener and the status page read the same tables.
#[derive(Debug)]
pub struct Edge {
    pub(crate) proxy: Proxy,
    pub(crate) certs: TlsCerts,
    pub(crate) state: Mutex<EdgeState>,
    pub(crate) mode: EdgeMode,
    pub(crate) source: Option<PathBuf>,
    pub(crate) gates: Gates,
    /// One read of the file at a time, so an older one never replaces a newer one.
    reading: Mutex<()>,
}

impl Edge {
    /// An edge serving `plan`; fails when its tables cannot be built.
    pub fn new(
        plan: EdgePlan,
        mode: EdgeMode,
        source: Option<PathBuf>,
    ) -> Result<Arc<Self>, String> {
        let proxy = Proxy::new(plan.route_table()?, proxy_config(&plan));
        let certs = TlsCerts::new(plan.cert_table()?);
        serve_challenges(&plan, &proxy)?;
        let (acme, handle) = acme_for(&plan, &certs, &proxy);
        let state = EdgeState {
            plan,
            loaded_at: Utc::now(),
            last_error: None,
            acme,
            acme_handle: handle,
        };
        Ok(Arc::new(Self {
            proxy,
            certs,
            state: Mutex::new(state),
            mode,
            source,
            gates: Gates::default(),
            reading: Mutex::new(()),
        }))
    }

    pub(crate) fn state(&self) -> std::sync::MutexGuard<'_, EdgeState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Swaps in `plan`'s routes and certificates, both or neither: a plan whose tables cannot be
    /// built is refused, and the tables serving now stay.
    pub fn apply(&self, plan: EdgePlan) -> Result<(), String> {
        let routes = plan.route_table()?;
        let certs = plan.cert_table()?;
        let mut state = self.state();
        if (plan.https, plan.http, &plan.admin)
            != (state.plan.https, state.plan.http, &state.plan.admin)
            || plan.trusted_proxies != state.plan.trusted_proxies
            || plan.response_timeout != state.plan.response_timeout
        {
            eprintln!(
                "[edge] listen, trustedProxies and responseTimeout changes take effect on the next start"
            );
        }
        if plan.acme != state.plan.acme || plan.uncovered_hosts() != state.plan.uncovered_hosts() {
            state.acme_handle = None;
            self.certs.replace(certs);
            let (acme, handle) = acme_for(&plan, &self.certs, &self.proxy);
            state.acme = acme;
            state.acme_handle = handle;
        } else if let Some(handle) = &state.acme_handle {
            handle.set_file_certs(plan.file_entries())?;
        } else {
            self.certs.replace(certs);
        }
        if plan.challenges != state.plan.challenges {
            serve_challenges(&plan, &self.proxy)?;
        }
        self.proxy.replace_routes(routes);
        state.plan = plan;
        state.loaded_at = Utc::now();
        state.last_error = None;
        drop(state);
        self.serve_gates();
        Ok(())
    }

    /// Serves the plan's gates; one that cannot listen yet is logged and tried again.
    fn serve_gates(&self) {
        let (plans, drain) = {
            let state = self.state();
            (state.plan.gates.clone(), state.plan.drain)
        };
        for problem in self.gates.apply(&plans, drain) {
            eprintln!("[edge] {problem}");
        }
    }

    /// Reads `config` now and swaps it in whole, or refuses it with its reason.
    pub fn reload(&self, config: &Path) -> Result<(), String> {
        let _one = self.reading.lock().unwrap_or_else(PoisonError::into_inner);
        let loaded = load_edge_file(config).and_then(|plan| self.apply(plan));
        match &loaded {
            Ok(()) => {
                eprintln!("[edge] reloaded {}", config.display());
                self.report_skipped();
            }
            Err(why) => self.refuse(why),
        }
        loaded
    }

    /// Logs the certificates `skipBadCerts` left out.
    pub(crate) fn report_skipped(&self) {
        for cert in &self.state().plan.skipped_certs {
            let hosts = cert.hosts.join(", ");
            eprintln!(
                "[edge] not serving the certificate for {hosts}: {}",
                cert.why
            );
        }
    }

    /// Records a refused file; the tables in use stay.
    pub fn refuse(&self, why: &str) {
        eprintln!("[edge] refused the new configuration, keeping the current one: {why}");
        self.state().last_error = Some((Utc::now(), why.to_owned()));
    }

    /// Binds the plan's listeners (shared with `SO_REUSEPORT`, so the next version of the edge
    /// can start beside this one) and serves until `shutdown` turns true, then drains.
    pub fn listen(
        self: &Arc<Self>,
        shutdown: &watch::Receiver<bool>,
    ) -> Result<Vec<JoinHandle<()>>, String> {
        let plan = self.state().plan.clone();
        let bind = |addr| {
            blok_router::bind_reuseport(addr).map_err(|e| format!("cannot listen on {addr}: {e}"))
        };
        let stop = |rx: &watch::Receiver<bool>| {
            let mut rx = rx.clone();
            async move {
                let _ = rx.wait_for(|stopping| *stopping).await;
            }
        };
        let mut tasks = Vec::new();
        if let Some(addr) = plan.https {
            let (listener, proxy, certs) = (bind(addr)?, self.proxy.clone(), self.certs.clone());
            let (stop, drain) = (stop(shutdown), plan.drain);
            tasks.push(tokio::spawn(async move {
                if let Err(err) =
                    blok_router::serve_tls_draining(listener, proxy, certs, stop, drain).await
                {
                    eprintln!("[edge] TLS listener on {addr} stopped: {err}");
                }
            }));
        }
        if let Some(addr) = plan.http {
            let (listener, proxy) = (bind(addr)?, self.proxy.clone());
            let (stop, drain) = (stop(shutdown), plan.drain);
            tasks.push(match plan.https {
                Some(https) => tokio::spawn(blok_router::serve_redirect_draining(
                    listener,
                    proxy,
                    https.port(),
                    stop,
                    drain,
                )),
                None => tokio::spawn(blok_router::serve_draining(listener, proxy, stop, drain)),
            });
        }
        self.serve_gates();
        let (edge, stop) = (Arc::clone(self), stop(shutdown));
        tasks.push(tokio::spawn(async move {
            stop.await;
            edge.gates.stop().await;
        }));
        Ok(tasks)
    }
}

fn proxy_config(plan: &EdgePlan) -> ProxyConfig {
    let mut config = ProxyConfig {
        trusted_proxies: plan.trusted_proxies.clone(),
        behind_proxy: plan.behind_proxy,
        ..ProxyConfig::default()
    };
    if let Some(longest) = plan.response_timeout {
        config.response_timeout = longest;
    }
    config
}

/// Answers the file's own HTTP-01 challenges; with `acme` the manager answers its own.
fn serve_challenges(plan: &EdgePlan, proxy: &Proxy) -> Result<(), String> {
    if plan.acme.is_some() {
        return Ok(());
    }
    let store = MemoryChallenges::new();
    for c in &plan.challenges {
        store
            .put_http01(&c.token, &c.key_authorization)
            .map_err(|e| format!("challenges: {e}"))?;
    }
    proxy.set_acme_challenges(Arc::new(store));
    Ok(())
}

/// Starts ACME when `plan` asks for it; the result is what the status page shows.
fn acme_for(
    plan: &EdgePlan,
    certs: &TlsCerts,
    proxy: &Proxy,
) -> (Result<(), String>, Option<AcmeHandle>) {
    let Some(spec) = &plan.acme else {
        return (Ok(()), None);
    };
    let hosts = plan.uncovered_hosts();
    match start_acme(spec, &hosts, certs, proxy, plan.file_entries()) {
        Ok(handle) => (Ok(()), Some(handle)),
        Err(why) => {
            eprintln!("[edge] {why}");
            (Err(why), None)
        }
    }
}

/// How often the watched file (and the certificate files it names) is checked.
pub const WATCH_EVERY: Duration = Duration::from_secs(1);

/// Each watched file's modification time and size: a change in any reloads the file.
fn fingerprint(config: &Path, plan: &EdgePlan) -> Vec<Option<(SystemTime, u64)>> {
    let mut files: Vec<PathBuf> = vec![config.to_path_buf()];
    files.extend(plan.certs.iter().map(|c| c.cert_file.clone()));
    files.extend(plan.skipped_certs.iter().map(|c| c.cert_file.clone()));
    files
        .iter()
        .map(|f| {
            let meta = std::fs::metadata(f).ok()?;
            Some((meta.modified().ok()?, meta.len()))
        })
        .collect()
}

/// Polls `config` every `every` until `shutdown`: a changed file is read and checked, then
/// swapped in whole, or refused with its reason logged while the current tables keep serving.
pub fn spawn_watch(
    edge: Arc<Edge>,
    config: PathBuf,
    every: Duration,
    mut shutdown: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut seen = fingerprint(&config, &edge.state().plan);
        loop {
            tokio::select! {
                _ = shutdown.wait_for(|stopping| *stopping) => return,
                () = tokio::time::sleep(every) => {}
            }
            let now = fingerprint(&config, &edge.state().plan);
            if now == seen {
                let gates = edge.state().plan.gates.len();
                if edge.gates.list().len() < gates {
                    edge.serve_gates();
                }
                continue;
            }
            // A refusal is logged and kept for the status page.
            let _ = edge.reload(&config);
            // The plan may name other certificate files now. The file's own entry stays the one
            // seen before it was read, so an edit made meanwhile is read next.
            seen = fingerprint(&config, &edge.state().plan);
            if let (Some(kept), Some(read)) = (seen.first_mut(), now.first()) {
                *kept = *read;
            }
        }
    })
}
