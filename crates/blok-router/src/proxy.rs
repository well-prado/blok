//! The proxy itself: route by host, forward, stream back, tunnel upgrades.

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use bytes::Bytes;
use http::header::{CONTENT_LENGTH, CONTENT_TYPE, HOST, HeaderValue};
use http::{Request, Response, StatusCode};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Empty, Full};
use hyper::body::Incoming;
use hyper::upgrade::OnUpgrade;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::{TokioExecutor, TokioIo};

use crate::acme::{ACME_CHALLENGE_PATH, ChallengeStore};
use crate::compress::{Accepts, compress};
use crate::headers::{Forwarded, restore_upgrade, strip_hop_by_hop, upgrade_request};
use crate::health::Health;
use crate::load::{CountedBody, HostTraffic, InFlight, Load, UpstreamLoad};
use crate::outbound::Outbound;
use crate::table::{Route, RouteTable, Upstream, normalize_host};

/// Any error a proxied body can end with.
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;
/// The body of every request and response the proxy hands on: streamed, never collected.
pub type ProxyBody = BoxBody<Bytes, BoxError>;

/// Wait between two rounds over the upstreams of a route that has a `retry_for`.
const RETRY_EVERY: Duration = Duration::from_millis(250);

/// How the proxy talks to clients and upstreams.
#[derive(Debug, Clone)]
pub struct ProxyConfig {
    /// `X-Forwarded-Proto` sent upstream for requests on a plain listener (`http`, or `https` when
    /// TLS terminates in front of the router); the TLS listener always sends `https`.
    pub scheme: String,
    /// Longest wait to open a connection to an upstream.
    pub connect_timeout: Duration,
    /// How long an idle upstream connection stays in the pool.
    pub idle_timeout: Duration,
    /// Longest wait for an upstream's response head (504 past it); a streamed body has no limit.
    pub response_timeout: Duration,
    /// How long an upstream that refused a connection is skipped.
    pub unhealthy_for: Duration,
    /// Peers whose `X-Forwarded-For` chain is kept (a load balancer in front); every other
    /// peer's is replaced by its own address.
    pub trusted_proxies: Vec<IpAddr>,
    /// Every request comes through a proxy that terminates TLS and sets `X-Forwarded-*` (a cloud's
    /// ingress): what it sent goes upstream unchanged. Off, a caller could forge its address.
    pub behind_proxy: bool,
}

impl Default for ProxyConfig {
    fn default() -> Self {
        Self {
            scheme: "http".to_owned(),
            connect_timeout: Duration::from_secs(5),
            idle_timeout: Duration::from_secs(90),
            response_timeout: Duration::from_mins(1),
            unhealthy_for: Duration::from_secs(5),
            trusted_proxies: Vec::new(),
            behind_proxy: false,
        }
    }
}

/// The listener a request came in on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scheme {
    /// Plain HTTP: `X-Forwarded-Proto` is [`ProxyConfig::scheme`].
    Plain,
    /// Terminated TLS: `X-Forwarded-Proto: https`.
    Tls,
}

/// The reverse proxy. Cheap to clone; every clone shares the table, the pool and health.
#[derive(Debug, Clone)]
pub struct Proxy {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    routes: ArcSwap<RouteTable>,
    client: Client<HttpConnector, ProxyBody>,
    health: Health,
    load: Load,
    config: ProxyConfig,
    /// HTTP-01 answers, served on plain listeners before routing (P1-4).
    challenges: RwLock<Option<Arc<dyn ChallengeStore>>>,
}

impl Proxy {
    /// A proxy serving `table`.
    pub fn new(table: RouteTable, config: ProxyConfig) -> Self {
        let mut connector = HttpConnector::new();
        connector.set_connect_timeout(Some(config.connect_timeout));
        connector.set_nodelay(true);
        let client = Client::builder(TokioExecutor::new())
            .pool_idle_timeout(config.idle_timeout)
            .build(connector);
        let load = Load::default();
        load.keep_routed(&table);
        let inner = Inner {
            routes: ArcSwap::from_pointee(table),
            client,
            health: Health::new(config.unhealthy_for),
            load,
            config,
            challenges: RwLock::new(None),
        };
        Self {
            inner: Arc::new(inner),
        }
    }

    /// Swaps in `table` atomically and returns the one it replaced. Requests already routed
    /// finish on their old route; open WebSocket tunnels are not touched.
    pub fn replace_routes(&self, table: RouteTable) -> Arc<RouteTable> {
        self.inner.load.keep_routed(&table);
        self.inner.routes.swap(Arc::new(table))
    }

    /// The table in use now.
    pub fn routes(&self) -> Arc<RouteTable> {
        self.inner.routes.load_full()
    }

    /// Answers ACME HTTP-01 challenges from `store` on plain listeners:
    /// `/.well-known/acme-challenge/<token>` with a pending token gets its key authorization
    /// before any route is looked at; any other token goes on to the app as before.
    pub fn set_acme_challenges(&self, store: Arc<dyn ChallengeStore>) {
        let mut slot = self
            .inner
            .challenges
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        *slot = Some(store);
    }

    fn acme_answer<B>(&self, req: &Request<B>) -> Option<Response<ProxyBody>> {
        let token = req.uri().path().strip_prefix(ACME_CHALLENGE_PATH)?;
        let store = self
            .inner
            .challenges
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()?;
        let answer = store.http01(token)?;
        let mut response = Response::new(
            Full::new(Bytes::from(answer))
                .map_err(BoxError::from)
                .boxed(),
        );
        response.headers_mut().insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/octet-stream"),
        );
        Some(response)
    }

    /// Whether `upstream` refused a connection lately and is skipped (passive health).
    pub fn upstream_resting(&self, upstream: &Upstream) -> bool {
        self.inner.health.is_resting(upstream)
    }

    /// Requests sent to each upstream and in flight on it. Only upstreams that got one are listed.
    pub fn upstream_load(&self) -> Vec<UpstreamLoad> {
        self.inner.load.snapshot()
    }

    /// What was answered for each host of the table. Only hosts that were asked for are listed.
    pub fn host_traffic(&self) -> Vec<HostTraffic> {
        self.inner.load.traffic()
    }

    /// Whether the redirecting listener sends `host` to `https` (an unknown host included).
    pub(crate) fn redirects(&self, host: &str) -> bool {
        self.inner
            .routes
            .load()
            .lookup(host)
            .is_none_or(|route| route.options().redirect_http)
    }

    /// Answers one request from `peer` on a plain listener.
    pub async fn handle(&self, req: Request<Incoming>, peer: SocketAddr) -> Response<ProxyBody> {
        self.handle_as(req, peer, Scheme::Plain).await
    }

    /// Answers one request from `peer` that arrived on `scheme`'s listener.
    pub(crate) async fn handle_as(
        &self,
        req: Request<Incoming>,
        peer: SocketAddr,
        scheme: Scheme,
    ) -> Response<ProxyBody> {
        if scheme == Scheme::Plain
            && let Some(answer) = self.acme_answer(&req)
        {
            return answer;
        }
        let Some(host) = request_host(&req) else {
            return plain(StatusCode::BAD_REQUEST, "missing Host");
        };
        let Some(route) = self.inner.routes.load().lookup(&host) else {
            return plain(
                StatusCode::MISDIRECTED_REQUEST,
                "no app is served at this host",
            );
        };
        if declared_length(&req).is_some_and(|len| {
            route
                .options()
                .max_request_body
                .is_some_and(|max| len > max)
        }) {
            return plain(StatusCode::PAYLOAD_TOO_LARGE, "request body too large");
        }
        let accepts = route.options().compress.then(|| Accepts::of(&req));
        let asked = Instant::now();
        let response = self.answer(req, peer, scheme, &host, &route).await;
        if let Some(host) = normalize_host(&host) {
            let status = response.status();
            self.inner.load.answered(&host, status, asked.elapsed());
        }
        match accepts {
            Some(accepts) => compress(response, accepts).await,
            None => response,
        }
    }

    /// The route's own answer: a file of its folder, else an upstream's response.
    async fn answer(
        &self,
        mut req: Request<Incoming>,
        peer: SocketAddr,
        scheme: Scheme,
        host: &str,
        route: &Route,
    ) -> Response<ProxyBody> {
        if let Some(dir) = &route.options().static_dir
            && let Some(file) = crate::static_files::answer(dir, &req).await
        {
            return file;
        }
        if route.upstreams().is_empty() {
            return match route.options().static_dir {
                Some(_) => plain(StatusCode::NOT_FOUND, "not found"),
                None => plain(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "no instance of this app is running",
                ),
            };
        }
        let upgrade =
            upgrade_request(req.headers()).map(|value| (value, hyper::upgrade::on(&mut req)));
        // An IPv4 client of a dual-stack listener is itself, not `::ffff:…`.
        let peer = peer.ip().to_canonical();
        let fwd = Forwarded {
            peer,
            trusted: self.inner.config.trusted_proxies.contains(&peer),
            keep: self.inner.config.behind_proxy,
            proto: match scheme {
                Scheme::Plain => &self.inner.config.scheme,
                Scheme::Tls => "https",
            },
            host,
        };
        let upgrade_value = upgrade.as_ref().map(|(value, _)| value.clone());
        let Ok(outbound) = Outbound::new(req, route.options(), &fwd, upgrade_value) else {
            return plain(StatusCode::BAD_REQUEST, "bad request target");
        };
        match self.send(outbound, route).await {
            Ok((response, inflight)) => respond(response, upgrade.map(|(_, on)| on), inflight),
            Err(refused) => refused,
        }
    }

    /// The answer of the first upstream that takes the connection. One that refuses it never saw
    /// the request, so any method is safe to send to the next.
    async fn send(
        &self,
        mut outbound: Outbound,
        route: &Route,
    ) -> Result<(Response<Incoming>, InFlight), Response<ProxyBody>> {
        let started = Instant::now();
        let mut untried = route.upstreams().len();
        loop {
            let Some(upstream) = self.inner.health.pick(route) else {
                return Err(plain(StatusCode::BAD_GATEWAY, "no upstream"));
            };
            untried = untried.saturating_sub(1);
            let last = untried == 0 && started.elapsed() >= route.options().retry_for;
            let Ok(request) = outbound.request(&upstream, !last) else {
                return Err(plain(StatusCode::BAD_REQUEST, "bad request target"));
            };
            let inflight = self.inner.load.begin(&upstream);
            let sent = tokio::time::timeout(
                self.inner.config.response_timeout,
                self.inner.client.request(request),
            );
            match sent.await {
                Ok(Ok(response)) => return Ok((response, inflight)),
                Ok(Err(err)) => {
                    let refused = err.is_connect();
                    if refused {
                        self.inner.health.mark_down(&upstream);
                    }
                    if !refused || last {
                        tracing::warn!(upstream = %upstream.authority(), error = %err, "upstream failed");
                        return Err(plain(StatusCode::BAD_GATEWAY, "upstream unavailable"));
                    }
                }
                Err(_) => return Err(plain(StatusCode::GATEWAY_TIMEOUT, "upstream timed out")),
            }
            drop(inflight);
            if untried == 0 {
                tokio::time::sleep(RETRY_EVERY).await;
            }
        }
    }
}

/// The host the client asked for: the request target's authority (HTTP/2, absolute form), else `Host`.
fn request_host<B>(req: &Request<B>) -> Option<String> {
    req.uri()
        .authority()
        .map(|a| a.as_str().to_owned())
        .or_else(|| {
            req.headers()
                .get(HOST)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        })
}

fn declared_length<B>(req: &Request<B>) -> Option<u64> {
    req.headers()
        .get(CONTENT_LENGTH)?
        .to_str()
        .ok()?
        .parse()
        .ok()
}

/// The upstream's response as the client gets it; a `101` starts the tunnel.
fn respond(
    mut response: Response<Incoming>,
    client: Option<OnUpgrade>,
    inflight: InFlight,
) -> Response<ProxyBody> {
    if response.status() == StatusCode::SWITCHING_PROTOCOLS {
        let Some(client) = client else {
            return plain(
                StatusCode::BAD_GATEWAY,
                "upstream switched protocols unasked",
            );
        };
        let upgrade = response.headers().get(http::header::UPGRADE).cloned();
        let upstream = hyper::upgrade::on(&mut response);
        tokio::spawn(async move {
            tunnel(client, upstream).await;
            drop(inflight);
        });
        strip_hop_by_hop(response.headers_mut());
        if let Some(value) = upgrade {
            restore_upgrade(response.headers_mut(), value);
        }
        return response.map(|_| empty());
    }
    strip_hop_by_hop(response.headers_mut());
    response.map(|body| {
        let body = CountedBody {
            body,
            _inflight: inflight,
        };
        body.map_err(BoxError::from).boxed()
    })
}

/// Copies bytes both ways between the client and the upstream until either side closes.
async fn tunnel(client: OnUpgrade, upstream: OnUpgrade) {
    let (client, upstream) = tokio::join!(client, upstream);
    let (Ok(client), Ok(upstream)) = (client, upstream) else {
        tracing::debug!("upgrade did not complete on both sides");
        return;
    };
    let (mut client, mut upstream) = (TokioIo::new(client), TokioIo::new(upstream));
    if let Err(err) = tokio::io::copy_bidirectional(&mut client, &mut upstream).await {
        tracing::debug!(error = %err, "tunnel closed");
    }
}

fn empty() -> ProxyBody {
    Empty::new().map_err(BoxError::from).boxed()
}

/// A short text answer from the router itself.
pub(crate) fn plain(status: StatusCode, text: &'static str) -> Response<ProxyBody> {
    let mut response = Response::new(
        Full::new(Bytes::from_static(text.as_bytes()))
            .map_err(BoxError::from)
            .boxed(),
    );
    *response.status_mut() = status;
    response.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    response
}
