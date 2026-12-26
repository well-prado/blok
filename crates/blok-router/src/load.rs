//! The load on each upstream: requests sent to it since the proxy started and those in flight now.
//! And each host's answers: how many, how many were 5xx and how long they took. `blokctl edge` reports
//! both (`GET /load`), and a host's agent turns the totals into rates and windows.

use std::collections::{HashMap, HashSet};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, PoisonError, RwLock};
use std::task::{Context, Poll};
use std::time::Duration;

use http::StatusCode;
use http::uri::Authority;
use hyper::body::{Body, Frame, SizeHint};

use crate::table::{Route, RouteTable, Upstream};

/// What the proxy counted for one upstream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpstreamLoad {
    /// The upstream's `host:port`.
    pub address: String,
    /// Requests sent to it so far. Starts at 0 when the proxy starts, and again when an upstream
    /// that left every route comes back.
    pub requests: u64,
    /// Requests it is answering now: until the body ends, or the WebSocket closes.
    pub inflight: u64,
}

/// What the proxy answered for one host of the table, its own refusals (no instance runs, none took
/// the connection) included. The totals start at 0 with the proxy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostTraffic {
    pub host: String,
    pub requests: u64,
    /// Those answered 5xx.
    pub errors: u64,
    /// Milliseconds from each request to the head of its answer, added up.
    pub time_ms: u64,
}

#[derive(Debug, Default)]
struct Answers {
    requests: AtomicU64,
    errors: AtomicU64,
    time_ms: AtomicU64,
}

impl Answers {
    fn add(&self, status: StatusCode, took: Duration) {
        let ms = u64::try_from(took.as_millis()).unwrap_or(u64::MAX);
        self.requests.fetch_add(1, Ordering::Relaxed);
        self.time_ms.fetch_add(ms, Ordering::Relaxed);
        if status.is_server_error() {
            self.errors.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[derive(Debug, Default)]
struct Counters {
    requests: AtomicU64,
    inflight: AtomicU64,
}

/// Counters by address, so they outlive table swaps.
#[derive(Debug, Default)]
pub(crate) struct Load {
    upstreams: RwLock<HashMap<Authority, Arc<Counters>>>,
    /// By normalized hostname; only those the table routes.
    hosts: RwLock<HashMap<String, Answers>>,
}

impl Load {
    /// Counts one request sent to `upstream`, in flight until the guard is dropped.
    pub(crate) fn begin(&self, upstream: &Upstream) -> InFlight {
        let known = self
            .upstreams
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(upstream.authority())
            .map(InFlight::start);
        known.unwrap_or_else(|| {
            let mut map = self
                .upstreams
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            InFlight::start(map.entry(upstream.authority().clone()).or_default())
        })
    }

    /// Counts one answer of `host`, a name of the table.
    pub(crate) fn answered(&self, host: &str, status: StatusCode, took: Duration) {
        if let Some(known) = self
            .hosts
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(host)
        {
            known.add(status, took);
        }
    }

    /// Forgets the upstreams no route of `table` names, once nothing is in flight on them, and the
    /// hosts it does not list.
    pub(crate) fn keep_routed(&self, table: &RouteTable) {
        let routed: HashSet<&Authority> = table
            .routes()
            .flat_map(Route::upstreams)
            .map(Upstream::authority)
            .collect();
        self.upstreams
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|addr, c| routed.contains(addr) || c.inflight.load(Ordering::Relaxed) > 0);
        let listed: HashSet<&str> = table.hosts().collect();
        let mut hosts = self.hosts.write().unwrap_or_else(PoisonError::into_inner);
        hosts.retain(|host, _| listed.contains(host.as_str()));
        for host in listed {
            if !hosts.contains_key(host) {
                hosts.insert(host.to_owned(), Answers::default());
            }
        }
    }

    /// Every upstream that got a request, by address.
    pub(crate) fn snapshot(&self) -> Vec<UpstreamLoad> {
        let map = self
            .upstreams
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        let mut all: Vec<UpstreamLoad> = map
            .iter()
            .map(|(addr, c)| UpstreamLoad {
                address: addr.to_string(),
                requests: c.requests.load(Ordering::Relaxed),
                inflight: c.inflight.load(Ordering::Relaxed),
            })
            .collect();
        all.sort_by(|a, b| a.address.cmp(&b.address));
        all
    }

    /// Every host that was asked for, by name.
    pub(crate) fn traffic(&self) -> Vec<HostTraffic> {
        let hosts = self.hosts.read().unwrap_or_else(PoisonError::into_inner);
        let mut all: Vec<HostTraffic> = hosts
            .iter()
            .map(|(host, a)| HostTraffic {
                host: host.clone(),
                requests: a.requests.load(Ordering::Relaxed),
                errors: a.errors.load(Ordering::Relaxed),
                time_ms: a.time_ms.load(Ordering::Relaxed),
            })
            .filter(|t| t.requests > 0)
            .collect();
        all.sort_by(|a, b| a.host.cmp(&b.host));
        all
    }
}

/// One request in flight; dropping it ends the count.
#[derive(Debug)]
pub(crate) struct InFlight(Arc<Counters>);

impl InFlight {
    fn start(counters: &Arc<Counters>) -> Self {
        counters.requests.fetch_add(1, Ordering::Relaxed);
        counters.inflight.fetch_add(1, Ordering::Relaxed);
        Self(Arc::clone(counters))
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.inflight.fetch_sub(1, Ordering::Relaxed);
    }
}

/// A response body that keeps its request in flight until it is sent whole or dropped.
#[derive(Debug)]
pub(crate) struct CountedBody<B> {
    pub(crate) body: B,
    pub(crate) _inflight: InFlight,
}

impl<B: Body + Unpin> Body for CountedBody<B> {
    type Data = B::Data;
    type Error = B::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<B::Data>, B::Error>>> {
        Pin::new(&mut self.body).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}
