//! `rateLimit` on an http route (ADR 0028): a GCRA counter per caller, in this process's memory.
//! Each replica counts its own requests, so N replicas let a caller through up to N times the
//! limit, unless `shared` counts them together in the project database (CORE-10).

use std::collections::HashMap;
use std::fmt::Write as _;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

use blok_domain::{HttpRateLimit, Principal, RateLimitBy};
use blok_engine::Engine;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::handler::{AnswerOptions, HttpAnswer, HttpBinding};

/// Callers kept before the first sweep of those whose allowance is full again.
pub(crate) const FIRST_SWEEP: usize = 10_000;

/// A route's limit and, per caller, the time its allowance is full again (GCRA's theoretical
/// arrival time, in microseconds): one integer per caller, no timer, no background task.
#[derive(Debug)]
pub struct RateLimiter {
    by: RateLimitBy,
    /// Time between two requests at the steady rate.
    interval_us: u64,
    /// How far ahead of now a caller's allowance may be spent: `limit` requests at once.
    burst_us: u64,
    callers: Mutex<Callers>,
    shared: Option<Shared>,
}

/// The built-in node that counts a `shared` limit, in `blok_limits`.
pub(crate) const LIMIT_NODE: &str = "limit/check@1";

/// A limit every replica counts in the project database.
#[derive(Debug)]
struct Shared {
    limit: u32,
    window_ms: u64,
    /// The last count failed: one log line when the database goes and none until it is back.
    down: AtomicBool,
}

impl Shared {
    /// How long the caller must wait, in ms (0: let through); an error when the database did
    /// not answer.
    async fn wait_ms(&self, engine: &Engine, key: String) -> Result<u64, String> {
        let input = json!({ "key": key, "limit": self.limit, "windowMs": self.window_ms });
        let counted = engine.call_guard(LIMIT_NODE, input).await;
        self.down.store(counted.is_err(), Ordering::Relaxed);
        let counted = counted.map_err(|err| err.code)?;
        if counted.get("allowed").and_then(Value::as_bool) == Some(true) {
            return Ok(0);
        }
        let wait = counted.get("retryAfterMs").and_then(Value::as_u64);
        Ok(wait.unwrap_or(1_000).max(1))
    }
}

#[derive(Debug)]
struct Callers {
    full_at: HashMap<String, u64>,
    sweep_at: usize,
}

impl RateLimiter {
    pub fn new(config: &HttpRateLimit) -> Result<Self, String> {
        let per_us = config.per_ms()?.saturating_mul(1_000);
        let interval_us = (per_us / u64::from(config.limit)).max(1);
        Ok(Self {
            by: config.by,
            interval_us,
            burst_us: interval_us.saturating_mul(u64::from(config.limit)),
            callers: Mutex::new(Callers {
                full_at: HashMap::new(),
                sweep_at: FIRST_SWEEP,
            }),
            shared: config.shared.then(|| Shared {
                limit: config.limit,
                window_ms: per_us / 1_000,
                down: AtomicBool::new(false),
            }),
        })
    }

    /// Counts one request of `caller` at `now_ms`: `None` lets it through, `Some(ms)` is how long
    /// until the caller may send the next one.
    pub fn check(&self, caller: &str, now_ms: u64) -> Option<u64> {
        let now = now_ms.saturating_mul(1_000);
        let mut callers = self.callers.lock().unwrap_or_else(PoisonError::into_inner);
        if callers.full_at.len() >= callers.sweep_at {
            callers.full_at.retain(|_, full_at| *full_at > now);
            // Many callers still counting: sweep again only once the map doubles (amortized O(1)).
            callers.sweep_at = FIRST_SWEEP.max(callers.full_at.len() * 2);
        }
        let start = callers.full_at.get(caller).map_or(now, |at| (*at).max(now));
        let next = start.saturating_add(self.interval_us);
        if next > now.saturating_add(self.burst_us) {
            return Some((next - now - self.burst_us).div_ceil(1_000));
        }
        match callers.full_at.get_mut(caller) {
            Some(at) => *at = next,
            None => drop(callers.full_at.insert(caller.to_owned(), next)),
        }
        None
    }

    /// Counts one request of the principal (under `by: subject`) or else of `client_ip`:
    /// `None` lets it through, `Some(s)` is the whole seconds to wait (at least 1).
    pub fn check_caller(
        &self,
        principal: Option<&Principal>,
        client_ip: Option<&str>,
        now_ms: u64,
    ) -> Option<u64> {
        let wait_ms = self.check(self.caller(principal, client_ip), now_ms)?;
        Some(whole_seconds(wait_ms))
    }

    /// [`Self::check_caller`] on `route`, counted for all replicas when the limit is `shared`.
    /// While the database does not answer, this replica counts alone: a limit never takes the
    /// route down with it.
    pub async fn admit(
        &self,
        engine: &Engine,
        route: &str,
        (principal, client_ip): (Option<&Principal>, Option<&str>),
        now_ms: u64,
    ) -> Option<u64> {
        let Some(shared) = &self.shared else {
            return self.check_caller(principal, client_ip, now_ms);
        };
        let caller = self.caller(principal, client_ip);
        let was_down = shared.down.load(Ordering::Relaxed);
        match shared.wait_ms(engine, shared_key(route, caller)).await {
            Ok(0) => None,
            Ok(wait_ms) => Some(whole_seconds(wait_ms)),
            Err(code) => {
                if !was_down {
                    engine.logger().error(&format!(
                        "{route}: the shared rateLimit could not be counted ({code}); each replica counts alone until the database answers."
                    ));
                }
                self.check_caller(principal, client_ip, now_ms)
            }
        }
    }

    fn caller<'a>(&self, principal: Option<&'a Principal>, ip: Option<&'a str>) -> &'a str {
        principal
            .filter(|_| self.by == RateLimitBy::Subject)
            .map(|p| p.subject.as_str())
            .or(ip)
            .unwrap_or("unknown")
    }
}

pub(crate) const fn whole_seconds(wait_ms: u64) -> u64 {
    let seconds = wait_ms.div_ceil(1_000);
    if seconds == 0 { 1 } else { seconds }
}

/// The caller's row on `route`: hashed, so no address or subject is kept in the table.
fn shared_key(route: &str, caller: &str) -> String {
    format!("rateLimit:{route}:{}", hashed(caller))
}

/// 128 bits of `text`'s SHA-256, in hex.
pub(crate) fn hashed(text: &str) -> String {
    let mut hex = String::with_capacity(32);
    for byte in Sha256::digest(text.as_bytes()).iter().take(16) {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// 429 when the caller spent its allowance on this route; `None` lets the request through.
pub(crate) async fn limit(
    binding: &HttpBinding,
    engine: &Engine,
    principal: Option<&Principal>,
    options: &AnswerOptions,
) -> Option<HttpAnswer> {
    let seconds = binding
        .rate_limit
        .as_ref()?
        .admit(
            engine,
            &binding.workflow_id,
            (principal, options.client_ip.as_deref()),
            options.clock.now_ms(),
        )
        .await?;
    Some(too_many(seconds))
}

/// The answer to a caller who may try again in `seconds`.
pub(crate) fn too_many(seconds: u64) -> HttpAnswer {
    let body = json!({
        "error": "rate_limited",
        "message": format!("Too many requests. Try again in {seconds} s."),
    });
    HttpAnswer {
        headers: vec![("retry-after".to_owned(), seconds.to_string())],
        ..HttpAnswer::json(429, body)
    }
}

/// The caller's address for `rateLimit`: the peer, or, when the peer is a proxy on a private
/// network (or unknown), the last `X-Forwarded-For` entry, the one that proxy added. An IPv6
/// caller counts by its /64, the block one host usually holds.
///
/// `forwarded_for` is every `X-Forwarded-For` line joined with `,` ([`join_forwarded_for`]): a
/// proxy may add its entry as a line of its own. A port on that entry (`203.0.113.7:51234`,
/// `[2001:db8::1]:443`) is dropped.
pub fn client_ip(peer: Option<IpAddr>, forwarded_for: Option<&str>) -> Option<String> {
    client_addr(peer, forwarded_for).map(caller_of)
}

/// The caller's own address, picked as [`client_ip`] picks it but whole (an IPv6 caller is not
/// cut to its /64; an IPv4-mapped one reads as IPv4): what a workflow reads as `${request.ip}`.
pub fn client_addr(peer: Option<IpAddr>, forwarded_for: Option<&str>) -> Option<IpAddr> {
    let hop = forwarded_for
        .filter(|_| peer.is_none_or(is_proxy_hop))
        .and_then(|list| list.rsplit(',').next())
        .and_then(parse_hop);
    hop.or(peer).map(|ip| match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        IpAddr::V4(_) => ip,
    })
}

/// The `rateLimit` key of an address [`client_addr`] picked: the address, or an IPv6 /64.
pub fn rate_limit_key(addr: IpAddr) -> String {
    caller_of(addr)
}

/// Joins the lines of a repeated `X-Forwarded-For` header in the order they came, as one list.
pub fn join_forwarded_for<'a>(lines: impl IntoIterator<Item = &'a str>) -> Option<String> {
    let joined: Vec<&str> = lines
        .into_iter()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    (!joined.is_empty()).then(|| joined.join(", "))
}

/// One `X-Forwarded-For` entry: a bare address, or one with a port (`a.b.c.d:port`, `[v6]:port`).
fn parse_hop(entry: &str) -> Option<IpAddr> {
    let entry = entry.trim();
    if let Ok(ip) = entry.parse::<IpAddr>() {
        return Some(ip);
    }
    if let Ok(socket) = entry.parse::<std::net::SocketAddr>() {
        return Some(socket.ip());
    }
    entry
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .and_then(|inner| inner.parse::<IpAddr>().ok())
}

fn is_proxy_hop(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => is_proxy_hop(IpAddr::V4(v4)),
            None => v6.is_loopback() || v6.is_unique_local() || v6.is_unicast_link_local(),
        },
    }
}

fn caller_of(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or_else(
            || {
                let [a, b, c, d, ..] = v6.segments();
                format!("{a:x}:{b:x}:{c:x}:{d:x}::/64")
            },
            |v4| v4.to_string(),
        ),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn limiter(limit: u32, per: &str) -> RateLimiter {
        RateLimiter::new(&HttpRateLimit {
            limit,
            per: per.to_owned(),
            by: RateLimitBy::Ip,
            shared: false,
        })
        .unwrap()
    }

    #[test]
    fn a_burst_of_limit_then_one_per_interval() {
        let rl = limiter(3, "3s");
        assert_eq!(rl.check("a", 0), None);
        assert_eq!(rl.check("a", 0), None);
        assert_eq!(rl.check("a", 0), None);
        assert_eq!(rl.check("a", 0), Some(1_000));
        assert_eq!(
            rl.check("b", 0),
            None,
            "another caller has its own allowance"
        );
        assert_eq!(rl.check("a", 999), Some(1));
        assert_eq!(rl.check("a", 1_000), None);
        assert_eq!(rl.check("a", 1_000), Some(1_000));
        // A refused request spends nothing: after a long pause the whole burst is back.
        for _ in 0..3 {
            assert_eq!(rl.check("a", 60_000), None);
        }
    }

    #[test]
    fn idle_callers_are_swept() {
        let rl = limiter(1, "1s");
        for i in 0..FIRST_SWEEP {
            assert_eq!(rl.check(&i.to_string(), 0), None);
        }
        assert_eq!(rl.check("late", 5_000), None);
        let callers = rl.callers.lock().unwrap();
        assert_eq!(callers.full_at.len(), 1);
    }

    #[test]
    fn the_proxy_hop_names_the_caller() {
        let public: IpAddr = "203.0.113.9".parse().unwrap();
        let lb: IpAddr = "10.0.0.2".parse().unwrap();
        // A direct caller cannot pick its address with a header.
        assert_eq!(
            client_ip(Some(public), Some("1.1.1.1")).unwrap(),
            "203.0.113.9"
        );
        // Behind a load balancer, the entry it appended counts, not what the client wrote.
        let xff = Some("6.6.6.6, 198.51.100.7");
        assert_eq!(client_ip(Some(lb), xff).unwrap(), "198.51.100.7");
        assert_eq!(client_ip(Some(lb), None).unwrap(), "10.0.0.2");
        let v6: IpAddr = "2001:db8:1:2:aaaa::1".parse().unwrap();
        assert_eq!(client_ip(Some(v6), None).unwrap(), "2001:db8:1:2::/64");
    }

    // CORE-38: a proxy that adds its entry as a line of its own, or with a port, still names
    // the caller instead of the proxy.
    #[test]
    fn every_line_counts_and_a_port_is_dropped() {
        let lb: IpAddr = "10.0.0.2".parse().unwrap();
        let joined = join_forwarded_for(["6.6.6.6", " 198.51.100.7 "]).unwrap();
        assert_eq!(joined, "6.6.6.6, 198.51.100.7");
        assert_eq!(client_ip(Some(lb), Some(&joined)).unwrap(), "198.51.100.7");
        assert_eq!(join_forwarded_for(["", " "]), None);
        for (xff, caller) in [
            ("6.6.6.6, 198.51.100.7:51234", "198.51.100.7"),
            ("[2001:db8:1:2::9]:443", "2001:db8:1:2::/64"),
            ("[2001:db8:1:2::9]", "2001:db8:1:2::/64"),
            ("2001:db8:1:2::9", "2001:db8:1:2::/64"),
            ("6.6.6.6, not-an-ip", "10.0.0.2"),
        ] {
            assert_eq!(client_ip(Some(lb), Some(xff)).unwrap(), caller, "{xff}");
        }
        let v6_hop = Some("[2001:db8:1:2::9]:443");
        assert_eq!(
            client_addr(Some(lb), v6_hop).unwrap().to_string(),
            "2001:db8:1:2::9"
        );
        let mapped: IpAddr = "::ffff:198.51.100.7".parse().unwrap();
        assert_eq!(
            client_addr(Some(mapped), None).unwrap().to_string(),
            "198.51.100.7"
        );
        // A direct public caller still cannot pick its address, port or not.
        let public: IpAddr = "203.0.113.9".parse().unwrap();
        let spoof = Some("1.1.1.1:80");
        assert_eq!(client_ip(Some(public), spoof).unwrap(), "203.0.113.9");
    }
}
