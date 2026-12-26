//! End-to-end: real upstream servers on 127.0.0.1, the proxy in front, real clients.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use blok_router::{
    HostTraffic, Proxy, ProxyConfig, Route, RouteOptions, RouteTable, RouterError, Upstream, serve,
};
use bytes::Bytes;
use futures::{SinkExt, StreamExt};
use http::{Request, Response, StatusCode};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Empty, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::service::service_fn;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::{TokioExecutor, TokioIo};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::sync::Notify;
use tokio::time::error::Elapsed;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::Role;

type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;
type Body = BoxBody<Bytes, Infallible>;
const WAIT: Duration = Duration::from_secs(5);

/// One fake app: answers its name, echoes headers, streams SSE, echoes WebSocket messages.
struct App {
    name: &'static str,
    release: Arc<Notify>,
}

async fn spawn_app(name: &'static str) -> std::io::Result<(SocketAddr, Arc<Notify>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let app = Arc::new(App {
        name,
        release: Arc::new(Notify::new()),
    });
    let release = app.release.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let app = app.clone();
            tokio::spawn(async move {
                let service = service_fn(move |req| {
                    let app = app.clone();
                    async move { Ok::<_, Infallible>(app.answer(req)) }
                });
                let conn = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service);
                let _ = conn.with_upgrades().await;
            });
        }
    });
    Ok((addr, release))
}

impl App {
    fn answer(&self, req: Request<Incoming>) -> Response<Body> {
        match req.uri().path() {
            "/headers" => {
                let mut lines: Vec<String> = req
                    .headers()
                    .iter()
                    .map(|(k, v)| format!("{k}: {}", v.to_str().unwrap_or("?")))
                    .collect();
                lines.sort();
                let mut response = text(lines.join("\n"));
                response
                    .headers_mut()
                    .insert("connection", http::HeaderValue::from_static("x-up-hop"));
                response
                    .headers_mut()
                    .insert("x-up-hop", http::HeaderValue::from_static("1"));
                response
                    .headers_mut()
                    .insert("keep-alive", http::HeaderValue::from_static("timeout=5"));
                response
            }
            "/sse" => self.sse(),
            "/ws" => websocket(req),
            // A body cut short comes back short, which is what a test compares.
            "/echo" => Response::new(BodyExt::boxed(StreamBody::new(
                req.into_body()
                    .into_data_stream()
                    .filter_map(|chunk| async { chunk.ok().map(|b| Ok(Frame::data(b))) }),
            ))),
            _ => text(self.name.to_owned()),
        }
    }

    /// First event now; the second and the end only after the test calls `release`.
    fn sse(&self) -> Response<Body> {
        let release = self.release.clone();
        let events = futures::stream::unfold(0u8, move |step| {
            let release = release.clone();
            async move {
                match step {
                    0 => Some((Ok(Frame::data(Bytes::from_static(b"data: first\n\n"))), 1)),
                    1 => {
                        release.notified().await;
                        Some((Ok(Frame::data(Bytes::from_static(b"data: second\n\n"))), 2))
                    }
                    _ => None,
                }
            }
        });
        let mut response = Response::new(BodyExt::boxed(StreamBody::new(events)));
        response.headers_mut().insert(
            "content-type",
            http::HeaderValue::from_static("text/event-stream"),
        );
        response
    }
}

fn text(body: String) -> Response<Body> {
    Response::new(Full::new(Bytes::from(body)).boxed())
}

fn websocket(mut req: Request<Incoming>) -> Response<Body> {
    let Some(key) = req
        .headers()
        .get("sec-websocket-key")
        .map(|k| derive_accept_key(k.as_bytes()))
    else {
        return text("not a websocket".to_owned());
    };
    let on_upgrade = hyper::upgrade::on(&mut req);
    tokio::spawn(async move {
        let Ok(upgraded) = on_upgrade.await else {
            return;
        };
        let mut ws = tokio_tungstenite::WebSocketStream::from_raw_socket(
            TokioIo::new(upgraded),
            Role::Server,
            None,
        )
        .await;
        while let Some(Ok(msg)) = ws.next().await {
            if (msg.is_text() || msg.is_binary()) && ws.send(msg).await.is_err() {
                break;
            }
        }
    });
    let mut response = Response::new(Empty::new().boxed());
    *response.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
    let headers = response.headers_mut();
    headers.insert("connection", http::HeaderValue::from_static("upgrade"));
    headers.insert("upgrade", http::HeaderValue::from_static("websocket"));
    if let Ok(accept) = key.parse() {
        headers.insert("sec-websocket-accept", accept);
    }
    response
}

fn route(addrs: &[SocketAddr], options: RouteOptions) -> Result<Route, RouterError> {
    let upstreams = addrs
        .iter()
        .map(|a| Upstream::parse(&a.to_string()))
        .collect::<Result<_, _>>()?;
    Route::new(upstreams, options)
}

async fn start_proxy(table: RouteTable) -> std::io::Result<(SocketAddr, Proxy)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let proxy = Proxy::new(
        table,
        ProxyConfig {
            unhealthy_for: Duration::from_secs(30),
            ..ProxyConfig::default()
        },
    );
    tokio::spawn(serve(listener, proxy.clone()));
    Ok((addr, proxy))
}

/// A port that refuses, for as long as the socket is kept: another test cannot get it.
fn dead_port() -> std::io::Result<(SocketAddr, TcpSocket)> {
    let socket = TcpSocket::new_v4()?;
    socket.bind(SocketAddr::from(([127, 0, 0, 1], 0)))?;
    Ok((socket.local_addr()?, socket))
}

struct Harness {
    proxy_addr: SocketAddr,
    proxy: Proxy,
    apps: Vec<(SocketAddr, Arc<Notify>)>,
    client: Client<HttpConnector, Full<Bytes>>,
}

async fn harness() -> Result<Harness, Box<dyn std::error::Error + Send + Sync>> {
    let mut apps = Vec::new();
    for name in ["app1", "app2", "app3"] {
        apps.push(spawn_app(name).await?);
    }
    let mut table = RouteTable::new();
    for (i, (addr, _)) in apps.iter().enumerate() {
        table = table.with_route(
            &format!("app{}.test", i + 1),
            route(&[*addr], RouteOptions::default())?,
        )?;
    }
    let (proxy_addr, proxy) = start_proxy(table).await?;
    let client = Client::builder(TokioExecutor::new()).build_http();
    Ok(Harness {
        proxy_addr,
        proxy,
        apps,
        client,
    })
}

impl Harness {
    async fn get(
        &self,
        host: &str,
        path: &str,
    ) -> Result<Response<Incoming>, Box<dyn std::error::Error + Send + Sync>> {
        let req = Request::get(format!("http://{}{path}", self.proxy_addr))
            .header("host", host)
            .body(Full::new(Bytes::new()))?;
        Ok(tokio::time::timeout(WAIT, self.client.request(req)).await??)
    }

    async fn get_text(
        &self,
        host: &str,
        path: &str,
    ) -> Result<(StatusCode, String), Box<dyn std::error::Error + Send + Sync>> {
        let response = self.get(host, path).await?;
        let status = response.status();
        let body = response.into_body().collect().await?.to_bytes();
        Ok((status, String::from_utf8(body.to_vec())?))
    }
}

#[tokio::test]
async fn routes_three_apps_by_host() -> TestResult {
    let h = harness().await?;
    for name in ["app1", "app2", "app3"] {
        assert_eq!(
            h.get_text(&format!("{name}.test"), "/").await?,
            (StatusCode::OK, name.to_owned())
        );
    }
    // Case, port and a trailing dot do not change the app.
    assert_eq!(h.get_text("APP2.test.:8080", "/").await?.1, "app2");
    Ok(())
}

#[tokio::test]
async fn unknown_host_is_misdirected() -> TestResult {
    let h = harness().await?;
    assert_eq!(
        h.get_text("nope.test", "/").await?.0,
        StatusCode::MISDIRECTED_REQUEST
    );
    Ok(())
}

#[tokio::test]
async fn fallback_route_takes_unknown_hosts() -> TestResult {
    let (app, _) = spawn_app("fallback").await?;
    let (proxy_addr, proxy) =
        start_proxy(RouteTable::new().with_fallback(route(&[app], RouteOptions::default())?))
            .await?;
    let h = Harness {
        proxy_addr,
        proxy,
        apps: vec![],
        client: Client::builder(TokioExecutor::new()).build_http(),
    };
    assert_eq!(
        h.get_text("anything.test", "/").await?,
        (StatusCode::OK, "fallback".to_owned())
    );
    Ok(())
}

#[tokio::test]
async fn upstream_down_is_bad_gateway() -> TestResult {
    let (dead, _held) = dead_port()?;
    let (proxy_addr, proxy) = start_proxy(
        RouteTable::new().with_route("down.test", route(&[dead], RouteOptions::default())?)?,
    )
    .await?;
    let h = Harness {
        proxy_addr,
        proxy,
        apps: vec![],
        client: Client::builder(TokioExecutor::new()).build_http(),
    };
    assert_eq!(
        h.get_text("down.test", "/").await?.0,
        StatusCode::BAD_GATEWAY
    );
    Ok(())
}

#[tokio::test]
async fn refused_upstream_is_skipped_and_round_robin_alternates() -> TestResult {
    let (a, _) = spawn_app("a").await?;
    let (b, _) = spawn_app("b").await?;
    let (dead, _held) = dead_port()?;
    let table = RouteTable::new()
        .with_route("rr.test", route(&[a, b], RouteOptions::default())?)?
        .with_route("half.test", route(&[dead, a], RouteOptions::default())?)?;
    let (proxy_addr, proxy) = start_proxy(table).await?;
    let h = Harness {
        proxy_addr,
        proxy,
        apps: vec![],
        client: Client::builder(TokioExecutor::new()).build_http(),
    };
    let mut seen = Vec::new();
    for _ in 0..4 {
        seen.push(h.get_text("rr.test", "/").await?.1);
    }
    assert_eq!(seen, ["a", "b", "a", "b"]);
    // The dead upstream is tried first; the live one answers that request too, and the next ones
    // while the dead one rests.
    for _ in 0..4 {
        assert_eq!(
            h.get_text("half.test", "/").await?,
            (StatusCode::OK, "a".to_owned())
        );
    }
    Ok(())
}

/// A connection refused is a request nobody saw: a `POST` goes to the next upstream, body and all.
#[tokio::test]
async fn a_refused_post_reaches_the_next_upstream_with_its_body() -> TestResult {
    let (live, _) = spawn_app("live").await?;
    let (dead, _held) = dead_port()?;
    let options = RouteOptions::default();
    let table = RouteTable::new().with_route("a.test", route(&[dead, live], options)?)?;
    let (addr, proxy) = start_proxy(table).await?;
    let client = Client::builder(TokioExecutor::new()).build_http();
    let sent = Bytes::from(vec![b'x'; 300_000]);
    let req = Request::post(format!("http://{addr}/echo"))
        .header("host", "a.test")
        .body(Full::new(sent.clone()))?;
    let response = tokio::time::timeout(WAIT, client.request(req)).await??;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.into_body().collect().await?.to_bytes(), sent);
    let refused = Upstream::parse(&dead.to_string())?;
    assert!(proxy.upstream_resting(&refused), "it was tried first");
    Ok(())
}

/// `retry_for`: an app that is starting again answers the request that came meanwhile.
#[tokio::test]
async fn a_route_that_retries_waits_for_its_app() -> TestResult {
    let (later, starts) = dead_port()?;
    let (gone, _held) = dead_port()?;
    let options = |retry_for| RouteOptions {
        retry_for,
        ..RouteOptions::default()
    };
    let table = RouteTable::new()
        .with_route("back.test", route(&[later], options(WAIT))?)?
        .with_route(
            "gone.test",
            route(&[gone], options(Duration::from_millis(600)))?,
        )?
        .with_route("off.test", Route::without_upstreams(options(WAIT)))?;
    let (proxy_addr, proxy) = start_proxy(table).await?;
    let client = Client::builder(TokioExecutor::new()).build_http();
    let h = Harness {
        proxy_addr,
        proxy,
        apps: vec![],
        client,
    };
    let start = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(700)).await;
        let listener = starts.listen(8)?;
        let (stream, _) = listener.accept().await?;
        let service = service_fn(|_| async { Ok::<_, Infallible>(text("back".to_owned())) });
        hyper::server::conn::http1::Builder::new()
            .serve_connection(TokioIo::new(stream), service)
            .await
            .map_err(std::io::Error::other)
    });
    let answered = h.get_text("back.test", "/").await?;
    assert_eq!(answered, (StatusCode::OK, "back".to_owned()));
    start.abort();
    let asked = std::time::Instant::now();
    assert_eq!(
        h.get_text("gone.test", "/").await?.0,
        StatusCode::BAD_GATEWAY
    );
    assert!(asked.elapsed() >= Duration::from_millis(600));
    // Nothing to wait for: the app has no instance.
    let asked = std::time::Instant::now();
    let off = h.get_text("off.test", "/").await?.0;
    assert_eq!(off, StatusCode::SERVICE_UNAVAILABLE);
    assert!(asked.elapsed() < Duration::from_millis(500));
    Ok(())
}

#[tokio::test]
async fn forwarded_headers_set_and_hop_by_hop_stripped() -> TestResult {
    let h = harness().await?;
    let req = Request::get(format!("http://{}/headers", h.proxy_addr))
        .header("host", "app1.test")
        .header("connection", "keep-alive, x-client-hop")
        .header("x-client-hop", "secret")
        .header("keep-alive", "timeout=5")
        .header("proxy-authorization", "Basic eDp5")
        .header("te", "trailers")
        .header("x-forwarded-for", "6.6.6.6")
        .header("x-forwarded-proto", "https")
        .header("x-kept", "yes")
        .body(Full::new(Bytes::new()))?;
    let response = tokio::time::timeout(WAIT, h.client.request(req)).await??;
    for hop in ["x-up-hop", "keep-alive"] {
        assert!(!response.headers().contains_key(hop), "response kept {hop}");
    }
    let body = String::from_utf8(response.into_body().collect().await?.to_bytes().to_vec())?;
    let lines: Vec<&str> = body.lines().collect();
    for want in [
        "host: app1.test",
        "x-forwarded-for: 127.0.0.1",
        "x-forwarded-proto: http",
        "x-forwarded-host: app1.test",
        "x-kept: yes",
    ] {
        assert!(lines.contains(&want), "missing {want:?} in {body}");
    }
    for hop in ["x-client-hop", "keep-alive", "proxy-authorization", "te"] {
        assert!(
            !lines.iter().any(|l| l.starts_with(&format!("{hop}:"))),
            "upstream got {hop}: {body}"
        );
    }
    assert!(
        !body.contains("6.6.6.6"),
        "untrusted X-Forwarded-For passed on: {body}"
    );
    Ok(())
}

#[tokio::test]
async fn sse_events_arrive_before_the_stream_ends() -> TestResult {
    let h = harness().await?;
    let response = h.get("app3.test", "/sse").await?;
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    let mut body = response.into_body();
    // The upstream holds the stream open until released: the first event must already be here.
    let first = tokio::time::timeout(WAIT, body.frame())
        .await?
        .ok_or("stream ended")??;
    assert_eq!(
        first.into_data().map_err(|_| "not data")?,
        Bytes::from_static(b"data: first\n\n")
    );
    h.apps[2].1.notify_one();
    let second = tokio::time::timeout(WAIT, body.frame())
        .await?
        .ok_or("stream ended")??;
    assert_eq!(
        second.into_data().map_err(|_| "not data")?,
        Bytes::from_static(b"data: second\n\n")
    );
    assert!(tokio::time::timeout(WAIT, body.frame()).await?.is_none());
    Ok(())
}

#[tokio::test]
async fn websocket_echoes_through_the_proxy() -> TestResult {
    let h = harness().await?;
    let stream = TcpStream::connect(h.proxy_addr).await?;
    let (mut ws, response) = tokio::time::timeout(
        WAIT,
        tokio_tungstenite::client_async("ws://app2.test/ws", stream),
    )
    .await??;
    assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
    for msg in [Message::text("hello"), Message::binary(vec![1u8, 2, 3])] {
        ws.send(msg.clone()).await?;
        let echoed = tokio::time::timeout(WAIT, ws.next())
            .await?
            .ok_or("closed")??;
        assert_eq!(echoed, msg);
    }
    ws.close(None).await?;
    Ok(())
}

#[tokio::test]
async fn http2_clients_are_routed_by_authority() -> TestResult {
    let h = harness().await?;
    let stream = TcpStream::connect(h.proxy_addr).await?;
    let (mut sender, conn) =
        hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(stream)).await?;
    tokio::spawn(conn);
    let req = Request::get("http://app3.test/").body(Empty::<Bytes>::new())?;
    let response = tokio::time::timeout(WAIT, sender.send_request(req)).await??;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.into_body().collect().await?.to_bytes(),
        Bytes::from_static(b"app3")
    );
    Ok(())
}

#[tokio::test]
async fn request_body_limit_answers_413() -> TestResult {
    let (app, _) = spawn_app("small").await?;
    let options = RouteOptions {
        max_request_body: Some(10),
        ..RouteOptions::default()
    };
    let (proxy_addr, _proxy) =
        start_proxy(RouteTable::new().with_route("small.test", route(&[app], options)?)?).await?;
    let client = Client::builder(TokioExecutor::new()).build_http();
    let req = Request::post(format!("http://{proxy_addr}/"))
        .header("host", "small.test")
        .body(Full::new(Bytes::from(vec![b'x'; 100])))?;
    let response = tokio::time::timeout(WAIT, client.request(req)).await??;
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    Ok(())
}

#[tokio::test]
async fn swapping_the_table_reroutes_new_requests() -> TestResult {
    let h = harness().await?;
    assert_eq!(h.get_text("app1.test", "/").await?.1, "app1");
    let swapped = RouteTable::new()
        .with_route("app1.test", route(&[h.apps[1].0], RouteOptions::default())?)?
        .with_route("new.test", route(&[h.apps[2].0], RouteOptions::default())?)?;
    let old = h.proxy.replace_routes(swapped);
    assert!(old.hosts().any(|host| host == "app3.test"));
    assert_eq!(h.get_text("app1.test", "/").await?.1, "app2");
    assert_eq!(h.get_text("new.test", "/").await?.1, "app3");
    assert_eq!(
        h.get_text("app3.test", "/").await?.0,
        StatusCode::MISDIRECTED_REQUEST
    );
    Ok(())
}

#[tokio::test]
async fn a_static_folder_answers_before_the_upstreams() -> TestResult {
    let (app, _) = spawn_app("dynamic").await?;
    let dir = std::env::temp_dir().join(format!("blok-router-static-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("docs"))?;
    std::fs::write(dir.join("app.css"), "body{}")?;
    std::fs::write(dir.join("docs/index.html"), "<h1>docs</h1>")?;
    std::fs::write(dir.join(".env"), "SECRET=1")?;
    let options = RouteOptions {
        static_dir: Some(dir.clone()),
        ..RouteOptions::default()
    };
    let only_files = RouteOptions {
        static_dir: Some(dir.clone()),
        ..RouteOptions::default()
    };
    let table = RouteTable::new()
        .with_route("mixed.test", route(&[app], options)?)?
        .with_route("files.test", Route::new(vec![], only_files)?)?;
    let (proxy_addr, _proxy) = start_proxy(table).await?;
    let client = Client::builder(TokioExecutor::new()).build_http();
    let get = |host: &'static str, path: &'static str| {
        let client = client.clone();
        async move {
            let req = Request::get(format!("http://{proxy_addr}{path}"))
                .header("host", host)
                .body(Empty::<Bytes>::new())?;
            let res = client.request(req).await?;
            let status = res.status();
            let ctype = res
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned();
            let body = res.into_body().collect().await?.to_bytes();
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>((status, ctype, body))
        }
    };
    let (status, ctype, body) = get("mixed.test", "/app.css").await?;
    assert_eq!(
        (status, ctype.as_str(), body.as_ref()),
        (StatusCode::OK, "text/css; charset=utf-8", &b"body{}"[..])
    );
    let (_, _, body) = get("mixed.test", "/docs/").await?;
    assert_eq!(body.as_ref(), b"<h1>docs</h1>");
    let (status, _, body) = get("mixed.test", "/api/x").await?;
    assert_eq!(status, StatusCode::OK);
    assert!(
        String::from_utf8_lossy(&body).contains("dynamic"),
        "a path with no file goes upstream"
    );
    let (_, _, body) = get("mixed.test", "/.env").await?;
    assert!(
        !String::from_utf8_lossy(&body).contains("SECRET"),
        "hidden files are never served"
    );
    let (status, _, _) = get("files.test", "/missing").await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

/// (requests, in flight) of `upstream`, once `inflight` is what the proxy counts there.
async fn load_with(proxy: &Proxy, upstream: SocketAddr, inflight: u64) -> Result<u64, Elapsed> {
    tokio::time::timeout(WAIT, async {
        loop {
            let load = proxy.upstream_load();
            if let Some(u) = load.iter().find(|u| u.address == upstream.to_string())
                && u.inflight == inflight
            {
                return u.requests;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
}

#[tokio::test]
async fn answers_are_counted_per_host_with_the_errors_of_the_edge_itself() -> TestResult {
    let h = harness().await?;
    let app1 = h.apps[0].0;
    // Nobody listens there: the edge answers 502 itself.
    let gone = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;
    h.proxy.replace_routes(
        RouteTable::new()
            .with_route("app1.test", route(&[app1], RouteOptions::default())?)?
            .with_route("down.test", route(&[gone], RouteOptions::default())?)?
            .with_route(
                "idle.test",
                Route::without_upstreams(RouteOptions::default()),
            )?,
    );
    for _ in 0..3 {
        h.get_text("App1.test", "/").await?;
    }
    h.get_text("down.test", "/").await?;
    h.get_text("idle.test", "/").await?;
    h.get_text("nobody.test", "/").await?;
    let counted = |list: Vec<HostTraffic>| -> Vec<(String, u64, u64)> {
        list.into_iter()
            .map(|t| (t.host, t.requests, t.errors))
            .collect()
    };
    let one = |host: &str, requests, errors| (host.to_owned(), requests, errors);
    assert_eq!(
        counted(h.proxy.host_traffic()),
        [
            one("app1.test", 3, 0),
            one("down.test", 1, 1),
            one("idle.test", 1, 1)
        ]
    );
    // A new table keeps the totals of the hosts it still lists.
    h.proxy.replace_routes(
        RouteTable::new().with_route("app1.test", route(&[app1], RouteOptions::default())?)?,
    );
    assert_eq!(counted(h.proxy.host_traffic()), [one("app1.test", 3, 0)]);
    Ok(())
}

#[tokio::test]
async fn requests_are_counted_per_upstream_until_their_body_ends() -> TestResult {
    let h = harness().await?;
    let (app1, app2, app3) = (h.apps[0].0, h.apps[1].0, h.apps[2].0);
    assert_eq!(h.proxy.upstream_load(), []);
    for _ in 0..5 {
        h.get_text("app1.test", "/").await?;
    }
    h.get_text("nobody.test", "/").await?;
    assert_eq!(load_with(&h.proxy, app1, 0).await?, 5);

    // A stream is in flight until its last event, not until its headers.
    let stream = h.get("app3.test", "/sse").await?;
    assert_eq!(load_with(&h.proxy, app3, 1).await?, 1);
    // Out of every route, it is still counted while it finishes.
    let only_app1 = || -> Result<RouteTable, RouterError> {
        RouteTable::new().with_route("app1.test", route(&[app1], RouteOptions::default())?)
    };
    h.proxy.replace_routes(only_app1()?);
    assert_eq!(load_with(&h.proxy, app3, 1).await?, 1);
    h.apps[2].1.notify_one();
    stream.into_body().collect().await?;
    assert_eq!(load_with(&h.proxy, app3, 0).await?, 1);
    // The next swap forgets it and keeps the total of the one still routed.
    h.proxy.replace_routes(only_app1()?);
    let left = h.proxy.upstream_load();
    assert_eq!(left.len(), 1, "{left:?}");
    assert_eq!(
        (left[0].address.as_str(), left[0].requests),
        (app1.to_string().as_str(), 5)
    );

    // A WebSocket is in flight until it closes.
    h.proxy.replace_routes(
        RouteTable::new().with_route("app2.test", route(&[app2], RouteOptions::default())?)?,
    );
    let socket = TcpStream::connect(h.proxy_addr).await?;
    let (mut ws, _) = tokio_tungstenite::client_async("ws://app2.test/ws", socket).await?;
    ws.send(Message::text("hi")).await?;
    tokio::time::timeout(WAIT, ws.next())
        .await?
        .ok_or("closed")??;
    assert_eq!(load_with(&h.proxy, app2, 1).await?, 1);
    drop(ws);
    assert_eq!(load_with(&h.proxy, app2, 0).await?, 1);
    Ok(())
}
