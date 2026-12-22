//! The route table: hostname to upstreams and options.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use http::uri::Authority;

use crate::error::RouterError;

/// One upstream an app listens on, as `host:port` (plain HTTP/1.1).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Upstream {
    authority: Authority,
}

impl Upstream {
    /// Parses `host:port`; the port is required.
    pub fn parse(addr: &str) -> Result<Self, RouterError> {
        let invalid = || RouterError::InvalidUpstream(addr.to_owned());
        let authority: Authority = addr.parse().map_err(|_| invalid())?;
        if authority.port_u16().is_none() || authority.as_str().contains('@') {
            return Err(invalid());
        }
        Ok(Self { authority })
    }

    /// The `host:port` requests are sent to.
    pub fn authority(&self) -> &Authority {
        &self.authority
    }
}

/// Per-route options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteOptions {
    /// Largest request body accepted, in bytes: a larger `Content-Length` gets 413, and a
    /// streamed body that goes past it is cut. `None` accepts any size.
    pub max_request_body: Option<u64>,
    /// A folder whose files a `GET` or `HEAD` gets before the upstreams are asked (a request
    /// for a path that names no file in it goes upstream). A route with a folder may have no
    /// upstream: then a path that names no file gets 404.
    pub static_dir: Option<PathBuf>,
    /// gzip or brotli by `Accept-Encoding` for text-like responses, from the folder and from the
    /// upstreams. On by default; a response its upstream already encoded is passed as it is.
    pub compress: bool,
    /// Whether [`crate::serve_redirect`]'s plain port sends this route to `https` (the default) or
    /// proxies it, for a host that has no certificate yet.
    pub redirect_http: bool,
    /// A request that no upstream accepted a connection for goes to each of the others once, then
    /// keeps trying for this long (an app that is starting again). Zero, the default, answers 502
    /// after the first round.
    pub retry_for: Duration,
}

impl Default for RouteOptions {
    fn default() -> Self {
        Self {
            max_request_body: None,
            static_dir: None,
            compress: true,
            redirect_http: true,
            retry_for: Duration::ZERO,
        }
    }
}

/// The upstreams of one app and how to reach them.
#[derive(Debug)]
pub struct Route {
    upstreams: Vec<Upstream>,
    options: RouteOptions,
    next: AtomicUsize,
}

impl Route {
    /// A route over `upstreams` (at least one, unless `options` has a `static_dir`), used in
    /// round robin.
    pub fn new(upstreams: Vec<Upstream>, options: RouteOptions) -> Result<Self, RouterError> {
        if upstreams.is_empty() && options.static_dir.is_none() {
            return Err(RouterError::NoUpstreams);
        }
        Ok(Self {
            upstreams,
            options,
            next: AtomicUsize::new(0),
        })
    }

    /// The route of an app that has nothing running: its folder's files, else 503.
    pub fn without_upstreams(options: RouteOptions) -> Self {
        Self {
            upstreams: Vec::new(),
            options,
            next: AtomicUsize::new(0),
        }
    }

    /// The route's upstreams, in the order given.
    pub fn upstreams(&self) -> &[Upstream] {
        &self.upstreams
    }

    /// The route's options.
    pub fn options(&self) -> &RouteOptions {
        &self.options
    }

    /// Every upstream once, starting at the next one in round robin.
    pub(crate) fn rotation(&self) -> impl Iterator<Item = &Upstream> {
        let len = self.upstreams.len().max(1);
        let start = self.next.fetch_add(1, Ordering::Relaxed) % len;
        self.upstreams.iter().cycle().skip(start).take(len)
    }
}

/// Hostname to route, plus an optional fallback for hosts it does not list.
///
/// Built once and never changed: a new configuration is a new table handed to
/// [`crate::Proxy::replace_routes`].
#[derive(Debug, Default)]
pub struct RouteTable {
    hosts: HashMap<String, Arc<Route>>,
    fallback: Option<Arc<Route>>,
}

impl RouteTable {
    /// An empty table: every host gets 421.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds `host` (any case, an optional port and trailing dot are ignored).
    pub fn with_route(mut self, host: &str, route: Route) -> Result<Self, RouterError> {
        let key = normalize_host(host).ok_or_else(|| RouterError::InvalidHost(host.to_owned()))?;
        if self.hosts.contains_key(&key) {
            return Err(RouterError::DuplicateHost(key));
        }
        self.hosts.insert(key, Arc::new(route));
        Ok(self)
    }

    /// Sends hosts the table does not list to `route` instead of answering 421.
    pub fn with_fallback(mut self, route: Route) -> Self {
        self.fallback = Some(Arc::new(route));
        self
    }

    /// The route for `host` (as sent by the client), or the fallback.
    pub fn lookup(&self, host: &str) -> Option<Arc<Route>> {
        normalize_host(host)
            .and_then(|key| self.hosts.get(&key).cloned())
            .or_else(|| self.fallback.clone())
    }

    /// Every route, the fallback included.
    pub(crate) fn routes(&self) -> impl Iterator<Item = &Route> {
        self.hosts.values().chain(&self.fallback).map(Arc::as_ref)
    }

    /// The hostnames the table routes, normalized.
    pub fn hosts(&self) -> impl Iterator<Item = &str> {
        self.hosts.keys().map(String::as_str)
    }
}

/// Lowercases `raw`, drops its port and a trailing dot; `None` when nothing valid is left.
pub fn normalize_host(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let host = if raw.starts_with('[') {
        &raw[..=raw.find(']')?]
    } else {
        match raw.rsplit_once(':') {
            Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
            Some(_) => return None,
            None => raw,
        }
    };
    let host = host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase();
    let valid =
        |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '[' | ']' | ':');
    (!host.is_empty() && host.chars().all(valid)).then_some(host)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_are_normalized() {
        assert_eq!(
            normalize_host("App.Example.COM:8443").as_deref(),
            Some("app.example.com")
        );
        assert_eq!(
            normalize_host("example.com.").as_deref(),
            Some("example.com")
        );
        assert_eq!(normalize_host("[::1]:80").as_deref(), Some("[::1]"));
        assert_eq!(normalize_host("a b"), None);
        assert_eq!(normalize_host(":80"), None);
        assert_eq!(normalize_host("x:y"), None);
    }

    #[test]
    fn upstreams_need_a_port() {
        assert!(Upstream::parse("127.0.0.1:8080").is_ok());
        assert!(Upstream::parse("127.0.0.1").is_err());
        assert!(Upstream::parse("user@host:1").is_err());
        assert_eq!(
            Route::new(vec![], RouteOptions::default()).err(),
            Some(RouterError::NoUpstreams)
        );
    }

    #[test]
    fn duplicate_and_fallback() -> Result<(), RouterError> {
        let route = || {
            Route::new(
                vec![Upstream::parse("127.0.0.1:1")?],
                RouteOptions::default(),
            )
        };
        let table = RouteTable::new().with_route("a.test", route()?)?;
        assert!(matches!(
            table.with_route("A.test:80", route()?),
            Err(RouterError::DuplicateHost(host)) if host == "a.test"
        ));
        let table = RouteTable::new().with_route("a.test", route()?)?;
        assert!(table.lookup("b.test").is_none());
        let table = table.with_fallback(route()?);
        assert!(table.lookup("b.test").is_some());
        Ok(())
    }

    #[test]
    fn rotation_is_round_robin() -> Result<(), RouterError> {
        let ups = vec![Upstream::parse("h:1")?, Upstream::parse("h:2")?];
        let route = Route::new(ups, RouteOptions::default())?;
        let firsts: Vec<_> = (0..4)
            .filter_map(|_| {
                route
                    .rotation()
                    .next()
                    .and_then(|u| u.authority().port_u16())
            })
            .collect();
        assert_eq!(firsts, vec![1, 2, 1, 2]);
        Ok(())
    }
}
