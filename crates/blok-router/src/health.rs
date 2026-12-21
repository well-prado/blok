//! Passive health: an upstream that refuses connections is skipped for a while.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use http::uri::Authority;

use crate::table::{Route, Upstream};

/// When each failed upstream may be tried again. Keyed by address, so it outlives table swaps.
#[derive(Debug)]
pub(crate) struct Health {
    down_until: Mutex<HashMap<Authority, Instant>>,
    cooldown: Duration,
}

impl Health {
    pub(crate) fn new(cooldown: Duration) -> Self {
        Self {
            down_until: Mutex::new(HashMap::new()),
            cooldown,
        }
    }

    /// The next upstream in round robin that is not resting; when all are, the next one anyway.
    pub(crate) fn pick(&self, route: &Route) -> Option<Upstream> {
        let order: Vec<&Upstream> = route.rotation().collect();
        let now = Instant::now();
        let map = self
            .down_until
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let up = |u: &&&Upstream| map.get(u.authority()).is_none_or(|until| now >= *until);
        order
            .iter()
            .find(up)
            .or(order.first())
            .map(|u| (*u).clone())
    }

    /// Rests `upstream` for the cooldown.
    pub(crate) fn mark_down(&self, upstream: &Upstream) {
        let mut map = self
            .down_until
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        map.retain(|_, until| *until > now);
        map.insert(upstream.authority().clone(), now + self.cooldown);
    }

    /// Whether `upstream` is resting after a refused connection.
    pub(crate) fn is_resting(&self, upstream: &Upstream) -> bool {
        let map = self
            .down_until
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        map.get(upstream.authority())
            .is_some_and(|until| Instant::now() < *until)
    }
}
