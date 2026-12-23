//! A gate in front of one app instance that may sleep (CLOUD-263): requests pass while the instance
//! is up and wait here while it is not, so the first request of a sleeping app is answered late,
//! never refused.
//!
//! The gate decides nothing: a host's agent shuts it before it freezes the instance
//! ([`Gate::shut`], refused while a request is in flight), sees who waits ([`Gate::held`]) and opens
//! it once the instance answers again ([`Gate::open`]). Shutting also closes the connections to the
//! instance, so no request is written to a process that is about to stop.

use std::future::Future;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use http::header::{HeaderValue, RETRY_AFTER};
use http::{Request, Response, StatusCode};
use hyper::body::Incoming;
use tokio::net::TcpListener;
use tokio::sync::Notify;

use crate::proxy::{Proxy, ProxyBody, ProxyConfig, plain};
use crate::table::{Route, RouteOptions, RouteTable, Upstream};

/// Longest a request waits for its instance: past it, 503 with `Retry-After`.
pub const HOLD_FOR: Duration = Duration::from_mins(1);
/// How long the gate waits for an instance that refuses connections though the gate is open (it is
/// starting again), as the routes in front of it do.
const RETRY_FOR: Duration = Duration::from_secs(5);

/// What a gate is doing, for the agent and the status page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateStatus {
    pub open: bool,
    /// Requests the instance is answering.
    pub inflight: u64,
    /// Requests waiting for it.
    pub held: usize,
    /// How long since the last request came.
    pub idle: Duration,
}

/// The gate of one instance. Cheap to clone; every clone is the same gate.
#[derive(Debug, Clone)]
pub struct Gate {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    instance: Upstream,
    hold_for: Duration,
    state: Mutex<State>,
    opened: Notify,
    /// Told when a request starts to wait; shared by the gates of an edge.
    waiting: Arc<Notify>,
}

#[derive(Debug)]
struct State {
    open: bool,
    /// A new one each time the gate shuts: dropping the old one closes its idle connections.
    proxy: Proxy,
    /// Requests let through whose answer has not started; [`Proxy::upstream_load`] counts the rest.
    passing: u64,
    held: usize,
    last_request: Instant,
}

fn proxy_to(instance: &Upstream) -> Proxy {
    let options = RouteOptions {
        compress: false,
        retry_for: RETRY_FOR,
        ..RouteOptions::default()
    };
    let route = Route::new(vec![instance.clone()], options.clone())
        .unwrap_or_else(|_| Route::without_upstreams(options));
    let config = ProxyConfig {
        // The edge in front set `X-Forwarded-*`, and its own limit is the one that counts.
        behind_proxy: true,
        response_timeout: Duration::from_hours(1),
        connect_timeout: Duration::from_secs(1),
        unhealthy_for: Duration::ZERO,
        ..ProxyConfig::default()
    };
    Proxy::new(RouteTable::new().with_fallback(route), config)
}

impl Gate {
    /// A shut gate in front of `instance`. `waiting` is notified when a request starts to wait.
    pub fn new(instance: Upstream, waiting: Arc<Notify>) -> Self {
        let state = State {
            open: false,
            proxy: proxy_to(&instance),
            passing: 0,
            held: 0,
            last_request: Instant::now(),
        };
        Self {
            inner: Arc::new(Inner {
                instance,
                hold_for: HOLD_FOR,
                state: Mutex::new(state),
                opened: Notify::new(),
                waiting,
            }),
        }
    }

    /// The instance behind the gate.
    pub fn instance(&self) -> &Upstream {
        &self.inner.instance
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Lets requests through, the waiting ones first.
    pub fn open(&self) {
        self.state().open = true;
        self.inner.opened.notify_waiters();
    }

    /// Holds requests from now on, when none is in flight and none came for `idle`; else changes
    /// nothing and answers what the gate is doing. A shut gate stays shut.
    pub fn shut(&self, idle: Duration) -> Result<(), GateStatus> {
        let mut state = self.state();
        if !state.open {
            return Ok(());
        }
        let status = status_of(&state);
        if status.inflight > 0 {
            // An answer that took long is no idle time.
            state.last_request = Instant::now();
        }
        if status.inflight > 0 || status.idle < idle {
            return Err(status);
        }
        state.open = false;
        state.proxy = proxy_to(&self.inner.instance);
        Ok(())
    }

    /// What the gate is doing now.
    pub fn status(&self) -> GateStatus {
        status_of(&self.state())
    }

    /// Whether requests wait here.
    pub fn held(&self) -> bool {
        self.state().held > 0
    }

    /// The proxy to send one request through, once the gate is open; `None` when it did not open
    /// in time.
    async fn pass(&self) -> Option<Passing> {
        if let Some(passing) = self.try_pass() {
            return Some(passing);
        }
        let _held = Held::new(self);
        self.inner.waiting.notify_one();
        let opened = async {
            loop {
                // Registered before the state is read, so an opening in between is not missed.
                let opened = self.inner.opened.notified();
                tokio::pin!(opened);
                opened.as_mut().enable();
                if let Some(passing) = self.try_pass() {
                    return passing;
                }
                opened.await;
            }
        };
        tokio::time::timeout(self.inner.hold_for, opened).await.ok()
    }

    fn try_pass(&self) -> Option<Passing> {
        let mut state = self.state();
        state.last_request = Instant::now();
        if !state.open {
            return None;
        }
        state.passing += 1;
        Some(Passing {
            gate: self.clone(),
            proxy: state.proxy.clone(),
        })
    }

    /// Answers one request of the edge at `peer`.
    pub(crate) async fn handle(
        &self,
        req: Request<Incoming>,
        peer: SocketAddr,
    ) -> Response<ProxyBody> {
        let Some(passing) = self.pass().await else {
            let mut late = plain(
                StatusCode::SERVICE_UNAVAILABLE,
                "this app did not wake in time",
            );
            late.headers_mut()
                .insert(RETRY_AFTER, HeaderValue::from_static("5"));
            return late;
        };
        // Once this answers, the body (or the WebSocket) still counts in the proxy's own load.
        passing.proxy.handle(req, peer).await
    }
}

fn status_of(state: &State) -> GateStatus {
    let answering: u64 = state.proxy.upstream_load().iter().map(|u| u.inflight).sum();
    GateStatus {
        open: state.open,
        inflight: answering.max(state.passing),
        held: state.held,
        idle: state.last_request.elapsed(),
    }
}

/// A request let through, until its answer starts.
struct Passing {
    gate: Gate,
    proxy: Proxy,
}

impl Drop for Passing {
    fn drop(&mut self) {
        self.gate.state().passing -= 1;
    }
}

/// A request that waits; a client that hangs up stops waiting.
struct Held<'a>(&'a Gate);

impl<'a> Held<'a> {
    fn new(gate: &'a Gate) -> Self {
        gate.state().held += 1;
        Self(gate)
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.0.state().held -= 1;
    }
}

/// Serves `gate` on `listener`, where the edges send the instance's requests, until `shutdown`;
/// then drains as [`crate::serve_draining`] does.
pub async fn serve_gate(
    listener: TcpListener,
    gate: Gate,
    shutdown: impl Future<Output = ()>,
    drain: Duration,
) {
    crate::server::serve_with(listener, shutdown, drain, move |req, peer| {
        let gate = gate.clone();
        async move { gate.handle(req, peer).await }
    })
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gate() -> Result<Gate, crate::RouterError> {
        Ok(Gate::new(Upstream::parse("127.0.0.1:1")?, Arc::default()))
    }

    #[tokio::test]
    async fn it_shuts_only_when_idle() -> Result<(), crate::RouterError> {
        let gate = gate()?;
        assert!(!gate.status().open, "a new gate holds");
        gate.open();
        let long = Duration::from_mins(1);
        assert!(gate.shut(long).is_err(), "it opened just now");
        let passing = gate.pass().await;
        assert!(passing.is_some());
        assert_eq!(gate.shut(Duration::ZERO).map_err(|s| s.inflight), Err(1));
        drop(passing);
        assert_eq!(gate.shut(Duration::ZERO), Ok(()));
        assert!(!gate.status().open);
        Ok(())
    }

    #[tokio::test]
    async fn a_held_request_passes_when_it_opens() -> Result<(), crate::RouterError> {
        let gate = gate()?;
        let waiter = tokio::spawn({
            let gate = gate.clone();
            async move { gate.pass().await.is_some() }
        });
        gate.inner.waiting.notified().await;
        assert!(gate.held());
        gate.open();
        assert_eq!(waiter.await.ok(), Some(true));
        assert!(!gate.held());
        assert_eq!(gate.status().inflight, 0);
        Ok(())
    }

    #[tokio::test]
    async fn a_client_that_hangs_up_is_not_held() -> Result<(), crate::RouterError> {
        let gate = gate()?;
        let gone = tokio::time::timeout(Duration::from_millis(20), gate.pass()).await;
        assert!(gone.is_err());
        assert!(!gate.held());
        Ok(())
    }
}
