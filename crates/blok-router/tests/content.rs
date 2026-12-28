//! Compression (P1-5) and static files (P1-6) end to end: a real upstream, the proxy in front, a
//! real client.

use std::convert::Infallible;
use std::io::Read;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use blok_router::{Proxy, ProxyConfig, Route, RouteOptions, RouteTable, Upstream, serve};
use bytes::Bytes;
use http::{HeaderMap, Request, Response, StatusCode};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Empty, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::service::service_fn;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::{TokioExecutor, TokioIo};
use tokio::net::TcpListener;
use tokio::sync::Notify;

type Error = Box<dyn std::error::Error + Send + Sync>;
type TestResult = Result<(), Error>;
type Body = BoxBody<Bytes, Infallible>;
const WAIT: Duration = Duration::from_secs(5);

fn page() -> String {
    "pack my box with five dozen liquor jugs\n".repeat(200)
}

/// `/<case>` answers one kind of response; `release` lets the streamed one finish.
fn upstream_answer(path: &str, release: &Arc<Notify>) -> Result<Response<Body>, http::Error> {
    let whole = |body: Vec<u8>| Full::new(Bytes::from(body)).boxed();
    let of = |mime: &str| Response::builder().header("content-type", mime);
    match path {
        "/etag" => of("text/html")
            .header("etag", "\"v1\"")
            .body(whole(page().into())),
        "/small" => of("text/plain").body(whole(b"tiny".to_vec())),
        "/image" => of("image/png").body(whole(page().into())),
        "/sse" => of("text/event-stream").body(whole(page().into())),
        "/fixed" => of("text/plain")
            .header("cache-control", "public, no-transform")
            .body(whole(page().into())),
        "/encoded" => of("text/plain")
            .header("content-encoding", "zstd")
            .header("etag", "\"z\"")
            .body(whole(page().into())),
        "/part" => of("text/plain")
            .status(206)
            .header("content-range", "bytes 0-7999/9000")
            .body(whole(page().into())),
        "/stream" => {
            let release = Arc::clone(release);
            let lines = futures::stream::unfold(0u8, move |step| {
                let release = Arc::clone(&release);
                async move {
                    match step {
                        0 => Some((Ok(Frame::data(Bytes::from_static(b"first\n"))), 1)),
                        1 => {
                            release.notified().await;
                            Some((Ok(Frame::data(Bytes::from_static(b"second\n"))), 2))
                        }
                        _ => None,
                    }
                }
            });
            of("application/x-ndjson").body(BodyExt::boxed(StreamBody::new(lines)))
        }
        _ => of("text/plain").body(whole(page().into())),
    }
}

async fn spawn_upstream(release: Arc<Notify>) -> std::io::Result<SocketAddr> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let release = Arc::clone(&release);
            tokio::spawn(async move {
                let service = service_fn(move |req: Request<Incoming>| {
                    let answer = upstream_answer(req.uri().path(), &release);
                    async move { answer }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    Ok(addr)
}

/// The proxy with three hosts: `app.test` (the upstream), `raw.test` (the same, not compressed)
/// and `files.test` (a folder of its own).
struct Edge {
    addr: SocketAddr,
    dir: PathBuf,
    release: Arc<Notify>,
    client: Client<HttpConnector, Empty<Bytes>>,
}

impl Drop for Edge {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn edge(name: &str) -> Result<Edge, Error> {
    let release = Arc::new(Notify::new());
    let app = Upstream::parse(&spawn_upstream(Arc::clone(&release)).await?.to_string())?;
    let dir = std::env::temp_dir().join(format!("blok-router-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let raw = RouteOptions {
        compress: false,
        ..RouteOptions::default()
    };
    let files = RouteOptions {
        static_dir: Some(dir.clone()),
        ..RouteOptions::default()
    };
    let table = RouteTable::new()
        .with_route(
            "app.test",
            Route::new(vec![app.clone()], RouteOptions::default())?,
        )?
        .with_route("raw.test", Route::new(vec![app], raw)?)?
        .with_route("files.test", Route::new(vec![], files)?)?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(serve(listener, Proxy::new(table, ProxyConfig::default())));
    Ok(Edge {
        addr,
        dir,
        release,
        client: Client::builder(TokioExecutor::new()).build_http(),
    })
}

impl Edge {
    async fn send(
        &self,
        method: &str,
        host: &str,
        path: &str,
        headers: &[(&str, &str)],
    ) -> Result<Response<Incoming>, Error> {
        let mut req = Request::builder()
            .method(method)
            .uri(format!("http://{}{path}", self.addr))
            .header("host", host);
        for (name, value) in headers {
            req = req.header(*name, *value);
        }
        Ok(tokio::time::timeout(WAIT, self.client.request(req.body(Empty::new())?)).await??)
    }

    async fn get(
        &self,
        host: &str,
        path: &str,
        headers: &[(&str, &str)],
    ) -> Result<(StatusCode, HeaderMap, Bytes), Error> {
        let (parts, body) = self.send("GET", host, path, headers).await?.into_parts();
        Ok((
            parts.status,
            parts.headers,
            body.collect().await?.to_bytes(),
        ))
    }
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
}

fn gunzip(bytes: &[u8]) -> std::io::Result<String> {
    let mut out = String::new();
    flate2::read::GzDecoder::new(bytes).read_to_string(&mut out)?;
    Ok(out)
}

#[tokio::test]
async fn responses_are_compressed_by_accept_encoding() -> TestResult {
    let edge = edge("encodings").await?;
    let (_, headers, body) = edge
        .get("app.test", "/etag", &[("accept-encoding", "gzip")])
        .await?;
    assert_eq!(header(&headers, "content-encoding"), "gzip");
    assert_eq!(header(&headers, "vary"), "accept-encoding");
    assert_eq!(header(&headers, "etag"), "W/\"v1\"", "not the same bytes");
    assert_eq!(gunzip(&body)?, page());
    let (_, headers, body) = edge
        .get("app.test", "/etag", &[("accept-encoding", "gzip, br")])
        .await?;
    assert_eq!(header(&headers, "content-encoding"), "br");
    assert!(body.len() < page().len() / 4);
    for accept in [None, Some(("accept-encoding", "gzip;q=0, identity"))] {
        let (_, headers, body) = edge
            .get("app.test", "/etag", &accept.into_iter().collect::<Vec<_>>())
            .await?;
        assert_eq!(header(&headers, "content-encoding"), "");
        assert_eq!(header(&headers, "vary"), "accept-encoding");
        assert_eq!(header(&headers, "etag"), "\"v1\"");
        assert_eq!(body, page().as_bytes());
    }
    Ok(())
}

#[tokio::test]
async fn some_responses_are_never_compressed() -> TestResult {
    let edge = edge("skips").await?;
    let accept = [("accept-encoding", "gzip, br")];
    for path in ["/small", "/image", "/sse", "/fixed", "/part"] {
        let (_, headers, _) = edge.get("app.test", path, &accept).await?;
        assert_eq!(header(&headers, "content-encoding"), "", "{path}");
    }
    let (_, headers, body) = edge.get("app.test", "/encoded", &accept).await?;
    assert_eq!(header(&headers, "content-encoding"), "zstd");
    assert_eq!(header(&headers, "etag"), "\"z\"");
    assert_eq!(body, page().as_bytes(), "passed as the upstream sent it");
    let (_, headers, _) = edge.get("raw.test", "/etag", &accept).await?;
    assert_eq!(header(&headers, "content-encoding"), "", "compress: false");
    let head = edge.send("HEAD", "app.test", "/etag", &accept).await?;
    assert_eq!(
        header(head.headers(), "content-length"),
        page().len().to_string()
    );
    Ok(())
}

#[tokio::test]
async fn a_compressed_stream_is_not_held_back() -> TestResult {
    let edge = edge("stream").await?;
    let response = edge
        .send("GET", "app.test", "/stream", &[("accept-encoding", "gzip")])
        .await?;
    assert_eq!(header(response.headers(), "content-encoding"), "gzip");
    let mut body = response.into_body();
    let mut seen = Vec::new();
    // The upstream sends its second line only after the client has read the first.
    let first = async {
        loop {
            let Some(frame) = body.frame().await else {
                return Err(Error::from("the stream ended early"));
            };
            seen.extend_from_slice(&frame?.into_data().unwrap_or_default());
            let mut out = Vec::new();
            let _ = flate2::read::GzDecoder::new(seen.as_slice()).read_to_end(&mut out);
            if out == b"first\n" {
                return Ok(());
            }
        }
    };
    tokio::time::timeout(WAIT, first).await??;
    edge.release.notify_one();
    seen.extend_from_slice(&body.collect().await?.to_bytes());
    assert_eq!(gunzip(&seen)?, "first\nsecond\n");
    Ok(())
}

#[tokio::test]
async fn files_answer_304_to_a_client_that_has_them() -> TestResult {
    let edge = edge("etag").await?;
    std::fs::write(edge.dir.join("a.txt"), page())?;
    let (status, headers, _) = edge.get("files.test", "/a.txt", &[]).await?;
    assert_eq!(status, StatusCode::OK);
    let (etag, modified) = (header(&headers, "etag"), header(&headers, "last-modified"));
    assert!(etag.starts_with('"') && !modified.is_empty());
    let (_, encoded, _) = edge
        .get("files.test", "/a.txt", &[("accept-encoding", "br")])
        .await?;
    let weak = header(&encoded, "etag");
    assert_eq!(weak, format!("W/{etag}"));
    let list = format!("\"x\", {weak}");
    for current in [
        ("if-none-match", etag),
        ("if-none-match", list.as_str()),
        ("if-none-match", "*"),
        ("if-modified-since", modified),
    ] {
        let (status, headers, body) = edge.get("files.test", "/a.txt", &[current]).await?;
        assert_eq!(status, StatusCode::NOT_MODIFIED, "{current:?}");
        assert!(body.is_empty());
        assert_eq!(header(&headers, "etag"), etag);
        assert_eq!(header(&headers, "vary"), "accept-encoding");
    }
    // A tag that does not match wins over a date that would.
    let stale = [("if-none-match", "\"x\""), ("if-modified-since", modified)];
    assert_eq!(
        edge.get("files.test", "/a.txt", &stale).await?.0,
        StatusCode::OK
    );
    std::fs::write(edge.dir.join("a.txt"), "another version")?;
    let (status, _, body) = edge
        .get("files.test", "/a.txt", &[("if-none-match", etag)])
        .await?;
    assert_eq!(
        (status, body.as_ref()),
        (StatusCode::OK, &b"another version"[..])
    );
    Ok(())
}

#[tokio::test]
async fn files_answer_ranges() -> TestResult {
    let edge = edge("ranges").await?;
    // Past what is read in one go, so ranges and the whole file are streamed too.
    let data: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(edge.dir.join("big.bin"), &data)?;
    let (status, headers, body) = edge.get("files.test", "/big.bin", &[]).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(header(&headers, "accept-ranges"), "bytes");
    assert_eq!(header(&headers, "content-length"), "300000");
    assert!(body == data, "the whole file");
    let etag = header(&headers, "etag").to_owned();
    for (range, first, last) in [
        ("bytes=100-299", 100, 299),
        ("bytes=-50", 299_950, 299_999),
        ("bytes=1000-", 1000, 299_999),
    ] {
        let sent = [("range", range), ("if-range", etag.as_str())];
        let (status, headers, body) = edge.get("files.test", "/big.bin", &sent).await?;
        assert_eq!(status, StatusCode::PARTIAL_CONTENT, "{range}");
        assert_eq!(
            header(&headers, "content-range"),
            format!("bytes {first}-{last}/300000")
        );
        assert!(body == data[first..=last], "{range}");
    }
    let (status, headers, _) = edge
        .get("files.test", "/big.bin", &[("range", "bytes=300000-")])
        .await?;
    assert_eq!(status, StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(header(&headers, "content-range"), "bytes */300000");
    let changed = [("range", "bytes=0-9"), ("if-range", "\"old\"")];
    let (status, _, body) = edge.get("files.test", "/big.bin", &changed).await?;
    assert_eq!((status, body.len()), (StatusCode::OK, data.len()));
    let head = edge.send("HEAD", "files.test", "/big.bin", &[]).await?;
    assert_eq!(header(head.headers(), "content-length"), "300000");
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn a_link_out_of_the_folder_is_not_served() -> TestResult {
    let edge = edge("links").await?;
    let outside = edge.dir.with_extension("secret");
    std::fs::write(&outside, "secret")?;
    std::os::unix::fs::symlink(&outside, edge.dir.join("leak.txt"))?;
    let status = edge.get("files.test", "/leak.txt", &[]).await?.0;
    std::fs::remove_file(&outside)?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    Ok(())
}

/// BLOK-727: a CDN encodes the brackets of `[id]-x.js`; what an encoding hides names no file.
#[tokio::test]
async fn an_encoded_address_gets_its_file_and_nothing_else() -> TestResult {
    let edge = edge("encoded").await?;
    std::fs::create_dir_all(edge.dir.join("a"))?;
    let outside = format!("{}-secret.txt", edge.dir.display());
    std::fs::write(&outside, "secret")?;
    for name in ["[id]-x.js", "two words.js", "a/b.js", ".env"] {
        std::fs::write(edge.dir.join(name), name)?;
    }
    let mut wrong = Vec::new();
    for path in [
        "/[id]-x.js",
        "/%5Bid%5D-x.js",
        "/two%20words.js",
        "/a/%62.js",
    ] {
        let status = edge.send("GET", "files.test", path, &[]).await?.status();
        if status != StatusCode::OK {
            wrong.push((path.to_owned(), status));
        }
    }
    let name = outside.rsplit('/').next().unwrap_or_default();
    for path in [
        "/%2eenv".to_owned(),
        "/a%2Fb.js".to_owned(),
        "/a%5Cb.js".to_owned(),
        "/a/b.js%00".to_owned(),
        "/%ff".to_owned(),
        "/%255Bid%255D-x.js".to_owned(),
        format!("/%2e%2e/{name}"),
        format!("/..%2F{name}"),
    ] {
        let status = edge.send("GET", "files.test", &path, &[]).await?.status();
        if status == StatusCode::OK {
            wrong.push((path, status));
        }
    }
    std::fs::remove_file(&outside)?;
    assert!(wrong.is_empty(), "{wrong:?}");
    Ok(())
}
