//! The load on each upstream: requests sent to it since the proxy started and those in flight now.
//! `blokctl edge` reports it (`GET /load`), and a host's agent turns the totals into a rate.

use std::collections::{HashMap, HashSet};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, PoisonError, RwLock};
use std::task::{Context, Poll};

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

#[derive(Debug, Default)]
struct Counters {
    requests: AtomicU64,
    inflight: AtomicU64,
}

/// Counters by address, so they outlive table swaps.
#[derive(Debug, Default)]
pub(crate) struct Load {
    upstreams: RwLock<HashMap<Authority, Arc<Counters>>>,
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

    /// Forgets the upstreams no route of `table` names, once nothing is in flight on them.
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
