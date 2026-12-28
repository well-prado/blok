//! Files a route serves from a folder before its upstreams (P1-6, P1-7 `static`): a `GET` or
//! `HEAD` whose path names a file inside the folder gets it; anything else goes upstream.
//!
//! Every file carries an `ETag` (its modification time and size) and `Last-Modified`, so a client
//! that has it gets `304`; a `GET` for one `Range` gets `206`, or `416` past the end. Several
//! ranges at once are answered with the whole file, as RFC 9110 §14.2 allows.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use futures::TryStreamExt;
use http::header::{
    ACCEPT_ENCODING, ACCEPT_RANGES, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, ETAG, HeaderMap,
    HeaderName, HeaderValue, IF_MODIFIED_SINCE, IF_NONE_MATCH, IF_RANGE, LAST_MODIFIED, RANGE,
    VARY,
};
use http::{Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Empty, Full, StreamBody};
use hyper::body::Frame;
use percent_encoding::percent_decode_str;
use tokio::io::AsyncReadExt;
use tokio_util::io::ReaderStream;

use crate::compress::is_compressible;
use crate::proxy::{BoxError, ProxyBody};

/// Up to this many bytes are read in the same blocking call that opens the file; more is streamed.
const INLINE: u64 = 64 * 1024;

/// The answer from the folder `root`, if `req` is a `GET` or `HEAD` that names a file in it.
pub(crate) async fn answer<B>(root: &Path, req: &Request<B>) -> Option<Response<ProxyBody>> {
    let head = req.method() == Method::HEAD;
    if req.method() != Method::GET && !head {
        return None;
    }
    let path = root.join(safe_relative(req.uri().path())?);
    let root = root.to_owned();
    let conditions = Conditions::of(req.headers(), head);
    // One trip to the blocking pool for the whole lookup.
    tokio::task::spawn_blocking(move || Some(open(&root, path)?.respond(&conditions)))
        .await
        .ok()
        .flatten()
}

/// The request path as a relative path, its `%XX` read once (BLOK-727): no `..`, no hidden segment
/// but `.well-known`, and no encoded `/`, `\\` or zero byte, written plainly or not.
fn safe_relative(path: &str) -> Option<PathBuf> {
    let mut rel = PathBuf::new();
    for segment in path.split('/').filter(|s| !s.is_empty()) {
        let name = percent_decode_str(segment).decode_utf8().ok()?;
        if is_hidden(&name) || name.contains(['/', '\\', '\0']) {
            return None;
        }
        rel.push(name.as_ref());
    }
    Some(rel)
}

fn is_hidden(name: &str) -> bool {
    name.starts_with('.') && name != ".well-known"
}

/// Windows and macOS may give a hidden file a name that does not start with a dot (BLOK-730).
fn hidden_by_another_name(inside: &Path) -> bool {
    let mut names = inside.components().map(|c| c.as_os_str().to_string_lossy());
    cfg!(any(windows, target_os = "macos")) && names.any(|name| is_hidden(&name))
}

/// A file of the folder, open, and what its headers say.
struct Found {
    file: File,
    len: u64,
    modified: Option<SystemTime>,
    content_type: &'static str,
}

fn open(root: &Path, mut path: PathBuf) -> Option<Found> {
    if std::fs::metadata(&path).ok()?.is_dir() {
        path.push("index.html");
    }
    // A link that leads out of the folder is not served.
    let path = std::fs::canonicalize(&path).ok()?;
    let inside = path.strip_prefix(std::fs::canonicalize(root).ok()?).ok()?;
    if hidden_by_another_name(inside) || !path.is_file() {
        return None;
    }
    let file = File::open(&path).ok()?;
    let meta = file.metadata().ok()?;
    Some(Found {
        len: meta.len(),
        modified: meta.modified().ok(),
        content_type: content_type(&path),
        file,
    })
}

/// The conditional and range headers of a request.
struct Conditions {
    head: bool,
    if_none_match: Option<String>,
    if_modified_since: Option<SystemTime>,
    if_range: Option<String>,
    range: Option<String>,
}

impl Conditions {
    fn of(headers: &HeaderMap, head: bool) -> Self {
        let joined = |name: HeaderName| {
            let values: Vec<&str> = headers
                .get_all(name)
                .iter()
                .filter_map(|v| v.to_str().ok())
                .collect();
            (!values.is_empty()).then(|| values.join(","))
        };
        Self {
            head,
            if_none_match: joined(IF_NONE_MATCH),
            if_modified_since: joined(IF_MODIFIED_SINCE)
                .and_then(|v| httpdate::parse_http_date(&v).ok()),
            if_range: joined(IF_RANGE),
            range: joined(RANGE),
        }
    }

    /// The client's copy is current. `If-None-Match` decides alone when it is sent.
    fn not_modified(&self, etag: &str, modified: Option<SystemTime>) -> bool {
        match &self.if_none_match {
            Some(tags) => tags
                .split(',')
                .map(str::trim)
                .any(|tag| tag == "*" || tag.strip_prefix("W/").unwrap_or(tag) == etag),
            None => self
                .if_modified_since
                .zip(modified)
                .is_some_and(|(since, modified)| whole_seconds(modified) <= since),
        }
    }

    /// The range to answer with; `If-Range` drops it when the file is no longer the one the
    /// client has a part of.
    fn part(&self, etag: &str, modified: Option<SystemTime>, len: u64) -> Part {
        let Some(range) = self.range.as_deref().filter(|_| !self.head) else {
            return Part::Whole;
        };
        let same_file = self.if_range.as_deref().is_none_or(|v| {
            v == etag
                || httpdate::parse_http_date(v)
                    .ok()
                    .zip(modified)
                    .is_some_and(|(date, modified)| whole_seconds(modified) == date)
        });
        if same_file {
            parse_range(range, len)
        } else {
            Part::Whole
        }
    }
}

/// Which bytes of a file a request gets.
#[derive(Debug, PartialEq, Eq)]
enum Part {
    Whole,
    /// `start` and the last byte, both included.
    Bytes(u64, u64),
    Unsatisfiable,
}

/// One `bytes=` range of a file of `len` bytes. Several ranges, another unit or a malformed value
/// mean the whole file.
fn parse_range(raw: &str, len: u64) -> Part {
    let Some((from, to)) = raw
        .trim()
        .strip_prefix("bytes=")
        .filter(|spec| !spec.contains(','))
        .and_then(|spec| spec.trim().split_once('-'))
    else {
        return Part::Whole;
    };
    let number = |raw: &str| {
        let digits = !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit());
        // Digits that do not fit a `u64` are past the end of any file.
        digits.then(|| raw.parse().unwrap_or(u64::MAX))
    };
    let last = len.saturating_sub(1);
    let (start, end) = match (number(from), number(to)) {
        (Some(start), Some(end)) if start <= end => (start, end.min(last)),
        (Some(start), None) if to.is_empty() => (start, last),
        (None, Some(suffix)) if from.is_empty() => {
            // The last `suffix` bytes; none at all cannot be satisfied.
            (
                if suffix == 0 {
                    len
                } else {
                    len.saturating_sub(suffix)
                },
                last,
            )
        }
        _ => return Part::Whole,
    };
    if start >= len {
        return Part::Unsatisfiable;
    }
    Part::Bytes(start, end)
}

/// HTTP dates have no fraction of a second.
fn whole_seconds(time: SystemTime) -> SystemTime {
    let secs = time.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    UNIX_EPOCH + Duration::from_secs(secs)
}

impl Found {
    fn etag(&self) -> String {
        let nanos = self
            .modified
            .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        format!("\"{nanos:x}-{:x}\"", self.len)
    }

    fn respond(self, conditions: &Conditions) -> Response<ProxyBody> {
        let etag = self.etag();
        let mut response = Response::new(empty());
        self.describe(response.headers_mut(), &etag);
        if conditions.not_modified(&etag, self.modified) {
            *response.status_mut() = StatusCode::NOT_MODIFIED;
            response.headers_mut().remove(CONTENT_TYPE);
            return response;
        }
        let (start, len) = match conditions.part(&etag, self.modified, self.len) {
            Part::Whole => (0, self.len),
            Part::Bytes(start, end) => {
                *response.status_mut() = StatusCode::PARTIAL_CONTENT;
                let range = format!("bytes {start}-{end}/{}", self.len);
                insert(response.headers_mut(), CONTENT_RANGE, &range);
                (start, end - start + 1)
            }
            Part::Unsatisfiable => {
                *response.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
                let range = format!("bytes */{}", self.len);
                insert(response.headers_mut(), CONTENT_RANGE, &range);
                response.headers_mut().remove(CONTENT_TYPE);
                return response;
            }
        };
        let headers = response.headers_mut();
        headers.insert(CONTENT_LENGTH, HeaderValue::from(len));
        if conditions.head {
            return response;
        }
        match body(self.file, start, len) {
            Ok(body) => response.map(|_| body),
            Err(err) => {
                tracing::warn!(error = %err, "a static file could not be read");
                let mut failed = Response::new(empty());
                *failed.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
                failed
            }
        }
    }

    /// The headers every answer about this file carries.
    fn describe(&self, headers: &mut HeaderMap, etag: &str) {
        headers.insert(CONTENT_TYPE, HeaderValue::from_static(self.content_type));
        headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        insert(headers, ETAG, etag);
        if let Some(modified) = self.modified {
            insert(headers, LAST_MODIFIED, &httpdate::fmt_http_date(modified));
        }
        if is_compressible(headers) {
            headers.insert(VARY, HeaderValue::from_name(ACCEPT_ENCODING));
        }
    }
}

fn insert(headers: &mut HeaderMap, name: HeaderName, value: &str) {
    if let Ok(value) = HeaderValue::from_str(value) {
        headers.insert(name, value);
    }
}

/// `len` bytes of `file` from `start`: read now when they are few, else streamed.
fn body(mut file: File, start: u64, len: u64) -> std::io::Result<ProxyBody> {
    if start > 0 {
        file.seek(SeekFrom::Start(start))?;
    }
    if len <= INLINE {
        let mut bytes = Vec::with_capacity(usize::try_from(len).unwrap_or_default());
        file.take(len).read_to_end(&mut bytes)?;
        return Ok(Full::new(Bytes::from(bytes))
            .map_err(BoxError::from)
            .boxed());
    }
    let part = tokio::fs::File::from_std(file).take(len);
    let frames = ReaderStream::with_capacity(part, 64 * 1024)
        .map_ok(Frame::data)
        .map_err(BoxError::from);
    Ok(BodyExt::boxed(StreamBody::new(frames)))
}

fn empty() -> ProxyBody {
    Empty::new().map_err(BoxError::from).boxed()
}

fn content_type(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("json" | "map") => "application/json",
        Some("txt") => "text/plain; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("wasm") => "application/wasm",
        Some("pdf") => "application/pdf",
        Some("xml") => "application/xml",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_stay_inside_the_folder() {
        assert_eq!(safe_relative("/a/b.css"), Some(PathBuf::from("a/b.css")));
        assert_eq!(safe_relative("/"), Some(PathBuf::new()));
        assert_eq!(safe_relative("/../etc/passwd"), None);
        assert_eq!(safe_relative("/a/%2e%2e/x"), None);
        assert_eq!(safe_relative("/.env"), None);
        assert!(safe_relative("/.well-known/x").is_some());
    }

    #[test]
    fn one_range_is_understood() {
        assert_eq!(parse_range("bytes=0-0", 10), Part::Bytes(0, 0));
        assert_eq!(parse_range("bytes=2-", 10), Part::Bytes(2, 9));
        assert_eq!(parse_range("bytes=2-99", 10), Part::Bytes(2, 9));
        assert_eq!(parse_range("bytes=-3", 10), Part::Bytes(7, 9));
        assert_eq!(parse_range("bytes=-99", 10), Part::Bytes(0, 9));
        assert_eq!(parse_range("bytes=10-", 10), Part::Unsatisfiable);
        assert_eq!(
            parse_range("bytes=99999999999999999999999-", 10),
            Part::Unsatisfiable
        );
        assert_eq!(parse_range("bytes=-0", 10), Part::Unsatisfiable);
        assert_eq!(parse_range("bytes=0-", 0), Part::Unsatisfiable);
        for whole in [
            "bytes=5-2",
            "bytes=0-1,3-4",
            "bytes=-",
            "bytes=+1-2",
            "lines=1-2",
        ] {
            assert_eq!(parse_range(whole, 10), Part::Whole, "{whole}");
        }
    }
}
