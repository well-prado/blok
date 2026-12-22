//! The S3 HTTP API: `<endpoint>/<bucket>/<key>`, or `<bucket>.<domain>/<key>` when the store has
//! a domain.
//!
//! The subset is what `@blok/storage`, the catalog's `s3` connector, Plane and the usual tools
//! use. What is left out answers `NotImplemented`, never a success that did something else.

pub use bucket::valid_name as valid_bucket_name;

mod bucket;
mod list;
mod multipart;
mod object;

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, Utc};

use crate::body::{Claims, Incoming};
use crate::checksum::Checksum;
use crate::chunked::{ChunkSigner, ChunkedDecoder};
use crate::cluster::{Cluster, Written};
use crate::commit::Committer;
use crate::index::{Change, ObjectIndex, Outcome};
use crate::keys::RootKey;
use crate::model::{BlobRecord, Credential};
use crate::sigv4::{Claim, Query, decode, param, parse_query};
use crate::{S3Error, now_ms, xml};

/// How long a removed key may still work on a running server.
const CREDENTIAL_TTL: Duration = Duration::from_secs(10);
/// The body of a control request (`Delete`, `CompleteMultipartUpload`).
const XML_LIMIT: usize = 2 << 20;
/// The largest single PUT or part, as in S3.
const MAX_PUT: u64 = 5 << 30;

type Result<T> = std::result::Result<T, S3Error>;

/// What the API is served with.
#[derive(Debug, Clone)]
pub struct Options {
    /// Answered by `GetBucketLocation`; any region is accepted in a signature.
    pub region: String,
    /// `<bucket>.<domain>` addresses a bucket.
    pub domain: Option<String>,
    /// `Access-Control-Allow-Origin`, for browsers that use presigned URLs; `None` sends none.
    pub cors_origin: Option<String>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            region: "us-east-1".to_owned(),
            domain: None,
            cors_origin: Some("*".to_owned()),
        }
    }
}

/// The store behind the API.
#[derive(Debug)]
pub struct Service {
    pub index: Arc<dyn ObjectIndex>,
    pub cluster: Arc<Cluster>,
    committer: Committer,
    root: RootKey,
    options: Options,
    credentials: Mutex<HashMap<String, (Option<Credential>, Instant)>>,
}

/// A request whose sender is known.
struct Call {
    parts: Parts,
    query: Query,
    who: Credential,
    payload: String,
    signer: ChunkSigner,
}

impl Call {
    fn header(&self, name: &str) -> Option<&str> {
        self.parts.headers.get(name).and_then(|v| v.to_str().ok())
    }

    fn param(&self, name: &str) -> Option<&str> {
        param(&self.query, name)
    }

    /// The first parameter or header that asks for something outside the subset.
    fn refuse(&self, params: &[&str], headers: &[&str]) -> Result<()> {
        let param = params.iter().find(|p| self.param(p).is_some());
        match param.or_else(|| {
            headers
                .iter()
                .find(|h| self.parts.headers.contains_key(**h))
        }) {
            None => Ok(()),
            Some(what) => Err(not_implemented(what)),
        }
    }

    /// The body as this request declares it.
    fn incoming(&self, body: Body) -> Result<Incoming> {
        let number = |name: &str| self.header(name).and_then(|v| v.parse::<u64>().ok());
        // Neither a length nor chunks: HTTP says there is no body.
        let empty = !self.parts.headers.contains_key(header::TRANSFER_ENCODING);
        let mut claims = Claims {
            length: number("content-length").or(empty.then_some(0)),
            md5: self.header("content-md5").map(decode_md5).transpose()?,
            checksum: Checksum::declared(&self.parts.headers)?,
            sha256: None,
        };
        let trailer = self.parts.headers.contains_key("x-amz-trailer");
        let chunked = match self.payload.as_str() {
            "UNSIGNED-PAYLOAD" => None,
            "STREAMING-AWS4-HMAC-SHA256-PAYLOAD" | "STREAMING-AWS4-HMAC-SHA256-PAYLOAD-TRAILER" => {
                Some(ChunkedDecoder::new(Some(self.signer.clone()), trailer))
            }
            "STREAMING-UNSIGNED-PAYLOAD-TRAILER" => Some(ChunkedDecoder::new(None, trailer)),
            hash if hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) => {
                claims.sha256 = Some(hash.to_owned());
                None
            }
            _ => return Err(S3Error::invalid("x-amz-content-sha256 is not valid.")),
        };
        if chunked.is_some() {
            claims.length = number("x-amz-decoded-content-length");
        } else if trailer {
            return Err(S3Error::invalid("x-amz-trailer needs an aws-chunked body."));
        }
        let length = claims.length.ok_or_else(|| {
            S3Error::new(
                411,
                "MissingContentLength",
                "You must provide the Content-Length HTTP header.",
            )
        })?;
        if length > MAX_PUT {
            return Err(S3Error::new(
                400,
                "EntityTooLarge",
                "Your proposed upload exceeds the maximum allowed size of 5 GiB. Use a multipart upload.",
            ));
        }
        Ok(Incoming::new(body, chunked, claims))
    }
}

fn not_implemented(what: &str) -> S3Error {
    S3Error::new(
        501,
        "NotImplemented",
        format!("{what} is not part of BLOK's S3 subset."),
    )
}

fn decode_md5(text: &str) -> Result<Vec<u8>> {
    STANDARD
        .decode(text)
        .ok()
        .filter(|raw| raw.len() == 16)
        .ok_or_else(|| {
            S3Error::new(
                400,
                "InvalidDigest",
                "The Content-MD5 you specified was invalid.",
            )
        })
}

impl Service {
    /// Must be called inside a tokio runtime: it starts the tasks that commit.
    pub fn new(
        index: Arc<dyn ObjectIndex>,
        cluster: Arc<Cluster>,
        root: RootKey,
        options: Options,
    ) -> Arc<Self> {
        Arc::new(Self {
            committer: Committer::start(&index),
            index,
            cluster,
            root,
            options,
            credentials: Mutex::default(),
        })
    }

    async fn credential(&self, access_key: &str) -> Result<Option<Credential>> {
        {
            let cache = self
                .credentials
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some((credential, at)) = cache.get(access_key)
                && at.elapsed() < CREDENTIAL_TTL
            {
                return Ok(credential.clone());
            }
        }
        let credential = self.index.credential(access_key).await?;
        let mut cache = self
            .credentials
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // Made-up keys must not fill the memory.
        if cache.len() >= 10_000 {
            cache.clear();
        }
        cache.insert(access_key.to_owned(), (credential.clone(), Instant::now()));
        Ok(credential)
    }

    async fn authenticate(&self, parts: Parts) -> Result<Call> {
        let query = parse_query(parts.uri.query().unwrap_or_default())?;
        let claim = Claim::read(&parts, &query, Utc::now())?;
        let who = self.credential(&claim.access_key).await?.ok_or_else(|| {
            S3Error::new(
                403,
                "InvalidAccessKeyId",
                "The access key Id you provided does not exist in our records.",
            )
        })?;
        let path = decode(parts.uri.path())?;
        let secret = self.root.secret(&who.access_key);
        let signer = claim.verify(&parts, &path, &query, &secret)?;
        Ok(Call {
            parts,
            query,
            who,
            payload: claim.payload,
            signer,
        })
    }

    /// The bucket and key a request names; empty when it names none.
    fn address(&self, parts: &Parts) -> Result<(String, String)> {
        let path = decode(parts.uri.path())?;
        let path = path.strip_prefix('/').unwrap_or(&path);
        let host = parts
            .headers
            .get(header::HOST)
            .and_then(|h| h.to_str().ok())
            .map(|h| h.rsplit_once(':').map_or(h, |(name, _)| name));
        if let (Some(domain), Some(host)) = (&self.options.domain, host)
            && let Some(bucket) = host
                .strip_suffix(domain.as_str())
                .and_then(|b| b.strip_suffix('.'))
        {
            return Ok((bucket.to_owned(), path.to_owned()));
        }
        let (bucket, key) = path.split_once('/').unwrap_or((path, ""));
        Ok((bucket.to_owned(), key.to_owned()))
    }

    async fn dispatch(self: &Arc<Self>, parts: Parts, body: Body) -> Result<Response> {
        let (bucket, key) = self.address(&parts)?;
        let call = self.authenticate(parts).await?;
        let method = call.parts.method.clone();
        let writes = !matches!(method, Method::GET | Method::HEAD);
        if (!bucket.is_empty() && !call.who.reaches(&bucket)) || (writes && call.who.read_only) {
            return Err(S3Error::denied("Access Denied."));
        }
        if bucket.is_empty() {
            return match method {
                Method::GET => self.list_buckets(&call).await,
                _ => Err(not_implemented("This request")),
            };
        }
        if key.is_empty() {
            return self.on_bucket(call, bucket, body).await;
        }
        if key.len() > 1024 {
            return Err(S3Error::new(
                400,
                "KeyTooLongError",
                "Your key is too long.",
            ));
        }
        if key.contains('\0') {
            return Err(S3Error::invalid("A key cannot hold a NUL character."));
        }
        if call.param("uploadId").is_some() || call.param("uploads").is_some() {
            return self.on_upload(call, bucket, key, body).await;
        }
        self.on_object(call, bucket, key, body).await
    }

    /// Commits a change and turns a refusal into its S3 error.
    async fn commit(&self, change: Change) -> Result<()> {
        match self.committer.apply(change).await? {
            Outcome::Done => Ok(()),
            Outcome::BucketExists => Err(S3Error::new(
                409,
                "BucketAlreadyOwnedByYou",
                "Your previous request to create the named bucket succeeded and you already own it.",
            )),
            Outcome::NoBucket => Err(S3Error::no_bucket()),
            Outcome::BucketNotEmpty => Err(S3Error::new(
                409,
                "BucketNotEmpty",
                "The bucket you tried to delete is not empty.",
            )),
            Outcome::KeyExists => Err(S3Error::precondition()),
            Outcome::NoUpload => Err(S3Error::no_upload()),
            Outcome::InvalidPart => Err(multipart::invalid_part()),
            Outcome::BlobGone => Err(S3Error::no_key()),
        }
    }

    /// Commits a change that refers to a blob just written, then looks after its last copies.
    async fn commit_written(
        self: &Arc<Self>,
        written: Option<Written>,
        change: impl FnOnce(Option<BlobRecord>) -> Change,
    ) -> Result<()> {
        let Some(written) = written else {
            return self.commit(change(None)).await;
        };
        let bytes_in = &self.cluster.metrics.bytes_in;
        bytes_in.fetch_add(written.size, Ordering::Relaxed);
        self.commit(change(Some(BlobRecord {
            blob: written.blob.clone(),
            size: written.size,
            placement: written.placement,
            needs_repair: written.short,
        })))
        .await?;
        if let Some(rest) = written.rest {
            let (service, blob) = (Arc::clone(self), written.blob);
            tokio::spawn(async move {
                if !rest.await.unwrap_or(false) {
                    service.ask_repair(&blob).await;
                }
            });
        }
        Ok(())
    }

    /// Marks a blob for repair. A failure is only logged: the scrub finds the blob later.
    pub(crate) async fn ask_repair(&self, blob: &str) {
        if let Err(e) = self.index.set_repair(blob, None, Some(now_ms())).await {
            tracing::warn!(blob, error = %e.message, "object repair not recorded");
        }
    }

    fn cors(&self, headers: &mut HeaderMap) {
        let origin = self.options.cors_origin.as_deref();
        if let Some(origin) = origin.and_then(|o| HeaderValue::from_str(o).ok()) {
            headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
            headers.insert(
                header::ACCESS_CONTROL_EXPOSE_HEADERS,
                HeaderValue::from_static("etag, content-length, content-range, content-type, last-modified, x-amz-request-id"),
            );
        }
    }

    /// The answer to a browser that asks before a cross-origin request. No secret is involved: a
    /// presigned URL or a signature still decides.
    fn preflight(&self, request: &HeaderMap) -> Response {
        if self.options.cors_origin.is_none() {
            return StatusCode::FORBIDDEN.into_response();
        }
        let mut response = StatusCode::NO_CONTENT.into_response();
        let headers = response.headers_mut();
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET, HEAD, PUT, POST, DELETE"),
        );
        if let Some(asked) = request.get(header::ACCESS_CONTROL_REQUEST_HEADERS) {
            headers.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, asked.clone());
        }
        headers.insert(
            header::ACCESS_CONTROL_MAX_AGE,
            HeaderValue::from_static("3600"),
        );
        response
    }
}

/// The S3 API. `/-/health` answers without a signature (no bucket is named `-`).
pub fn router(service: Arc<Service>) -> Router {
    Router::new()
        .route("/-/health", axum::routing::get(|| async { "ok" }))
        .fallback(handle)
        .with_state(service)
}

async fn handle(State(service): State<Arc<Service>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let head = parts.method == Method::HEAD;
    let metrics = &service.cluster.metrics;
    metrics.requests.fetch_add(1, Ordering::Relaxed);
    let id = format!(
        "{:016X}",
        now_ms().unsigned_abs() ^ rotate(metrics.requests.load(Ordering::Relaxed))
    );
    let mut response = if parts.method == Method::OPTIONS {
        service.preflight(&parts.headers)
    } else {
        let resource = parts.uri.path().to_owned();
        match service.dispatch(parts, body).await {
            Ok(response) => response,
            Err(e) => {
                let count = if e.status >= 500 {
                    &metrics.server_errors
                } else {
                    &metrics.client_errors
                };
                count.fetch_add(1, Ordering::Relaxed);
                error_response(&e, &resource, &id, head)
            }
        }
    };
    let headers = response.headers_mut();
    service.cors(headers);
    if let Ok(id) = HeaderValue::from_str(&id) {
        headers.insert("x-amz-request-id", id);
    }
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

/// Spreads a counter over the high bits, so that ids of one millisecond differ visibly.
fn rotate(n: u64) -> u64 {
    n.wrapping_mul(0x9E37_79B9_7F4A_7C15)
}

fn error_response(e: &S3Error, resource: &str, id: &str, head: bool) -> Response {
    let status = StatusCode::from_u16(e.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    if head {
        return status.into_response();
    }
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Error>{}{}{}{}</Error>",
        xml::tag("Code", e.code),
        xml::tag("Message", &e.message),
        xml::tag("Resource", resource),
        xml::tag("RequestId", id),
    );
    let mut response = (status, [(header::CONTENT_TYPE, "application/xml")], body).into_response();
    // The body may not have been read: the connection cannot carry another request.
    if status != StatusCode::NOT_FOUND {
        response
            .headers_mut()
            .insert(header::CONNECTION, HeaderValue::from_static("close"));
    }
    response
}

fn xml_response(root: &str, inner: &str) -> Response {
    (
        [(header::CONTENT_TYPE, "application/xml")],
        xml::document(root, inner),
    )
        .into_response()
}

fn time(ms: i64) -> DateTime<Utc> {
    DateTime::from_timestamp_millis(ms).unwrap_or_default()
}

/// `2026-12-21T20:27:17.000Z`, as the XML answers write dates.
fn iso(ms: i64) -> String {
    time(ms).format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// `Mon, 21 Dec 2026 20:27:17 GMT`, as headers write them.
fn http_date(ms: i64) -> String {
    time(ms).format("%a, %d %b %Y %H:%M:%S GMT").to_string()
}

fn quoted(etag: &str) -> String {
    format!("\"{etag}\"")
}
