//! Requests on an object: put, copy, get, head, delete.

use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use axum::body::Body;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse as _, Response};
use bytes::Bytes;
use chrono::{DateTime, Utc};
use futures::{Stream, StreamExt as _, TryStreamExt as _};

use super::{Call, Result, Service, http_date, iso, not_implemented, quoted, xml_response};
use crate::blob::hex;
use crate::index::Change;
use crate::model::{Object, Segment};
use crate::sigv4::decode;
use crate::xml::tag;
use crate::{S3Error, StoreError, now_ms};

/// Headers of an upload kept with the object and sent back with it, besides `x-amz-meta-*`.
const KEPT: [&str; 6] = [
    "cache-control",
    "content-disposition",
    "content-encoding",
    "content-language",
    "content-type",
    "expires",
];
/// Asked for and not done, these would leave an object that is not what the client thinks.
const REFUSED: [&str; 7] = [
    "x-amz-object-lock-legal-hold",
    "x-amz-object-lock-mode",
    "x-amz-server-side-encryption",
    "x-amz-server-side-encryption-customer-algorithm",
    "x-amz-tagging",
    "x-amz-website-redirect-location",
    "x-amz-write-offset-bytes",
];
/// Bytes of `x-amz-meta-*`, names and values, as in S3.
const MAX_META: usize = 2 << 10;

/// The headers to keep with an object.
pub(super) fn kept_headers(call: &Call) -> Result<BTreeMap<String, String>> {
    call.refuse(&[], &REFUSED)?;
    let mut kept = BTreeMap::new();
    let mut meta = 0;
    for (name, value) in &call.parts.headers {
        let name = name.as_str();
        let text = String::from_utf8_lossy(value.as_bytes()).into_owned();
        if name.starts_with("x-amz-meta-") {
            meta += name.len() - "x-amz-meta-".len() + text.len();
            kept.insert(name.to_owned(), text);
        } else if name == "content-encoding" {
            // `aws-chunked` was the way here, not the object's encoding.
            let codings: Vec<&str> = text
                .split(',')
                .map(str::trim)
                .filter(|c| !c.is_empty() && *c != "aws-chunked")
                .collect();
            if !codings.is_empty() {
                kept.insert(name.to_owned(), codings.join(","));
            }
        } else if KEPT.contains(&name) {
            kept.insert(name.to_owned(), text);
        }
    }
    if meta > MAX_META {
        return Err(S3Error::new(
            400,
            "MetadataTooLarge",
            "Your metadata headers exceed the maximum allowed metadata size.",
        ));
    }
    kept.entry("content-type".to_owned())
        .or_insert_with(|| "binary/octet-stream".to_owned());
    Ok(kept)
}

/// `If-None-Match: *` on a write; other conditions on a write are not in the subset.
pub(super) fn only_if_absent(call: &Call) -> Result<bool> {
    call.refuse(&[], &["if-match"])?;
    match call.header("if-none-match") {
        None => Ok(false),
        Some("*") => Ok(true),
        Some(_) => Err(not_implemented("If-None-Match with an ETag on a write")),
    }
}

impl Service {
    pub(super) async fn on_object(
        self: &Arc<Self>,
        call: Call,
        bucket: String,
        key: String,
        body: Body,
    ) -> Result<Response> {
        call.refuse(
            &[
                "acl",
                "attributes",
                "legal-hold",
                "partNumber",
                "retention",
                "select",
                "tagging",
                "torrent",
                "versionId",
            ],
            &[],
        )?;
        match call.parts.method {
            Method::PUT if call.header("x-amz-copy-source").is_some() => {
                self.copy_object(&call, bucket, key).await
            }
            Method::PUT => self.put_object(&call, bucket, key, body).await,
            Method::GET | Method::HEAD => self.get_object(&call, &bucket, &key).await,
            Method::DELETE => {
                self.commit(Change::DeleteObject { bucket, key }).await?;
                Ok(StatusCode::NO_CONTENT.into_response())
            }
            _ => Err(not_implemented("This request on an object")),
        }
    }

    async fn put_object(
        self: &Arc<Self>,
        call: &Call,
        bucket: String,
        key: String,
        body: Body,
    ) -> Result<Response> {
        let headers = kept_headers(call)?;
        let only_if_absent = only_if_absent(call)?;
        let incoming = call.incoming(body)?;
        // Before the upload, not after it.
        self.known_bucket(&bucket).await?;
        let (written, md5) = incoming.store(&self.cluster).await?;
        let etag = hex(&md5);
        let mut object = Object {
            bucket,
            key,
            size: 0,
            etag: etag.clone(),
            headers,
            modified_ms: now_ms(),
            segments: Vec::new(),
        };
        self.commit_written(written, |blob| {
            if let Some(blob) = &blob {
                object.size = blob.size;
                object.segments.push(Segment {
                    blob: blob.blob.clone(),
                    size: blob.size,
                });
            }
            Change::PutObject {
                object: Box::new(object),
                blob,
                only_if_absent,
            }
        })
        .await?;
        Ok([(header::ETAG, quoted(&etag))].into_response())
    }

    /// A copy points at the same blobs: no byte moves.
    async fn copy_object(&self, call: &Call, bucket: String, key: String) -> Result<Response> {
        let source = call.header("x-amz-copy-source").unwrap_or_default();
        let source = decode(source.split('?').next().unwrap_or_default())?;
        if call
            .header("x-amz-copy-source")
            .is_some_and(|s| s.contains("?versionId="))
        {
            return Err(not_implemented("versionId"));
        }
        let (from_bucket, from_key) = source
            .strip_prefix('/')
            .unwrap_or(&source)
            .split_once('/')
            .ok_or_else(|| S3Error::invalid("x-amz-copy-source must be <bucket>/<key>."))?;
        if !call.who.reaches(from_bucket) {
            return Err(S3Error::denied("Access Denied."));
        }
        let mut object = self.found(from_bucket, from_key).await?;
        check_conditions(&call.parts.headers, &object, "x-amz-copy-source-")?;
        if call.header("x-amz-metadata-directive") == Some("REPLACE") {
            object.headers = kept_headers(call)?;
        } else {
            call.refuse(&[], &REFUSED)?;
            if (from_bucket, from_key) == (bucket.as_str(), key.as_str()) {
                return Err(S3Error::new(
                    400,
                    "InvalidRequest",
                    "This copy request is illegal because it is trying to copy an object to itself without changing the object's metadata.",
                ));
            }
        }
        (object.bucket, object.key, object.modified_ms) = (bucket, key, now_ms());
        let result =
            tag("LastModified", iso(object.modified_ms)) + &tag("ETag", quoted(&object.etag));
        self.commit(Change::PutObject {
            object: Box::new(object),
            blob: None,
            only_if_absent: only_if_absent(call)?,
        })
        .await?;
        Ok(xml_response("CopyObjectResult", &result))
    }

    async fn found(&self, bucket: &str, key: &str) -> Result<Object> {
        if let Some(object) = self.index.object(bucket, key).await? {
            return Ok(object);
        }
        self.known_bucket(bucket).await?;
        Err(S3Error::no_key())
    }

    async fn get_object(
        self: &Arc<Self>,
        call: &Call,
        bucket: &str,
        key: &str,
    ) -> Result<Response> {
        let object = self.found(bucket, key).await?;
        let mut headers = object_headers(&object)?;
        if let Err(e) = check_conditions(&call.parts.headers, &object, "") {
            if e.status != 304 {
                return Err(e);
            }
            headers.remove(header::CONTENT_TYPE);
            return Ok((StatusCode::NOT_MODIFIED, headers).into_response());
        }
        override_headers(call, &mut headers)?;
        let asked = call
            .header("range")
            .filter(|_| if_range_holds(call, &object))
            .and_then(parse_range);
        let (status, range) = match asked {
            None => (StatusCode::OK, 0..object.size),
            Some(asked) => (StatusCode::PARTIAL_CONTENT, asked.of(object.size)?),
        };
        if status == StatusCode::PARTIAL_CONTENT {
            let text = format!("bytes {}-{}/{}", range.start, range.end - 1, object.size);
            headers.insert(header::CONTENT_RANGE, value(&text)?);
        }
        let length = range.end - range.start;
        headers.insert(header::CONTENT_LENGTH, length.into());
        if call.parts.method == Method::HEAD || length == 0 {
            return Ok((status, headers).into_response());
        }
        let body = self.stream(object.segments, range).await?;
        let bytes_out = &self.cluster.metrics.bytes_out;
        bytes_out.fetch_add(length, Ordering::Relaxed);
        Ok((status, headers, Body::from_stream(body)).into_response())
    }

    /// The bytes `range` of the segments put together. The first block is read before the answer
    /// starts, so that an object that cannot be read is an error and not a cut download.
    pub(crate) async fn stream(
        self: &Arc<Self>,
        segments: Vec<Segment>,
        range: Range<u64>,
    ) -> std::result::Result<
        impl Stream<Item = std::result::Result<Bytes, StoreError>> + Send + 'static + use<>,
        StoreError,
    > {
        let mut parts = Vec::new();
        let mut at = 0;
        for segment in segments {
            let (start, end) = (at, at + segment.size);
            at = end;
            if end > range.start && start < range.end {
                let inside = range.start.max(start) - start..range.end.min(end) - start;
                parts.push((segment.blob, inside));
            }
        }
        let mut parts = parts.into_iter();
        let Some((blob, inside)) = parts.next() else {
            return Err(StoreError::Corrupt("an object without bytes".to_owned()));
        };
        let first = self.read_blob(blob, inside).await?;
        let service = Arc::clone(self);
        let rest = futures::stream::iter(parts)
            .then(move |(blob, inside)| {
                let service = Arc::clone(&service);
                async move { service.read_blob(blob, inside).await }
            })
            .try_flatten();
        Ok(first.chain(rest))
    }

    async fn read_blob(
        self: &Arc<Self>,
        blob: String,
        range: Range<u64>,
    ) -> std::result::Result<
        impl Stream<Item = std::result::Result<Bytes, StoreError>> + Send + 'static + use<>,
        StoreError,
    > {
        // With no more members than copies, every blob is on every member.
        let placement = if self.cluster.members().len() > self.cluster.copies() {
            let record = self.index.blob(&blob).await?;
            record.ok_or(StoreError::Missing)?.placement
        } else {
            let members = self.cluster.members().iter();
            members.map(|m| m.name.clone()).collect()
        };
        let service = Arc::clone(self);
        self.cluster
            .read(blob, placement, range, move |blob| {
                let (service, blob) = (Arc::clone(&service), blob.to_owned());
                tokio::spawn(async move { service.ask_repair(&blob).await });
            })
            .await
    }
}

fn value(text: &str) -> Result<HeaderValue> {
    HeaderValue::from_bytes(text.as_bytes())
        .map_err(|_| S3Error::invalid("A header's value is not valid."))
}

fn object_headers(object: &Object) -> Result<HeaderMap> {
    let mut headers = HeaderMap::new();
    for (name, text) in &object.headers {
        if let Ok(name) = HeaderName::from_bytes(name.as_bytes()) {
            headers.insert(name, value(text)?);
        }
    }
    headers.insert(header::ETAG, value(&quoted(&object.etag))?);
    headers.insert(
        header::LAST_MODIFIED,
        value(&http_date(object.modified_ms))?,
    );
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    Ok(headers)
}

/// `response-content-type` and the like: a presigned URL that names the file it downloads.
fn override_headers(call: &Call, headers: &mut HeaderMap) -> Result<()> {
    for name in KEPT {
        if let Some(text) = call.param(&format!("response-{name}")) {
            headers.insert(HeaderName::from_static(name), value(text)?);
        }
    }
    Ok(())
}

fn etag_in(list: &str, etag: &str) -> bool {
    list.split(',').any(|item| {
        let item = item.trim();
        let item = item.strip_prefix("W/").unwrap_or(item);
        item == "*" || item.trim_matches('"') == etag
    })
}

fn date(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc2822(text)
        .ok()
        .map(|d| d.with_timezone(&Utc))
}

/// The `If-*` headers, in the order RFC 9110 gives them. A copy names them with a prefix.
fn check_conditions(headers: &HeaderMap, object: &Object, prefix: &str) -> Result<()> {
    let get = |name: &str| {
        headers
            .get(format!("{prefix}{name}"))
            .and_then(|v| v.to_str().ok())
    };
    let modified = object.modified_ms / 1000;
    if let Some(list) = get("if-match") {
        if !etag_in(list, &object.etag) {
            return Err(S3Error::precondition());
        }
    } else if let Some(since) = get("if-unmodified-since").and_then(date)
        && modified > since.timestamp()
    {
        return Err(S3Error::precondition());
    }
    let unchanged = if let Some(list) = get("if-none-match") {
        etag_in(list, &object.etag)
    } else {
        get("if-modified-since")
            .and_then(date)
            .is_some_and(|since| modified <= since.timestamp())
    };
    match (unchanged, prefix.is_empty()) {
        (false, _) => Ok(()),
        (true, true) => Err(S3Error::new(304, "NotModified", "Not Modified")),
        (true, false) => Err(S3Error::precondition()),
    }
}

fn if_range_holds(call: &Call, object: &Object) -> bool {
    call.header("if-range").is_none_or(|text| {
        date(text).map_or_else(
            || etag_in(text, &object.etag),
            |since| object.modified_ms / 1000 <= since.timestamp(),
        )
    })
}

/// A `Range` header's one range.
#[derive(Debug, Clone, Copy)]
enum Asked {
    /// `a-b` or `a-`, both ends in it.
    Between(u64, u64),
    /// `-n`.
    Last(u64),
}

/// `None`: not a single range, so the whole object is sent, as S3 does.
fn parse_range(text: &str) -> Option<Asked> {
    let (from, to) = text.trim().strip_prefix("bytes=")?.split_once('-')?;
    if from.is_empty() {
        return to.parse().ok().map(Asked::Last);
    }
    let from = from.parse().ok()?;
    let to = if to.is_empty() {
        u64::MAX
    } else {
        to.parse().ok()?
    };
    (from <= to).then_some(Asked::Between(from, to))
}

impl Asked {
    /// The part of an object of `size` bytes.
    fn of(self, size: u64) -> Result<Range<u64>> {
        let range = match self {
            Self::Between(from, to) => from..to.saturating_add(1).min(size),
            Self::Last(n) => size.saturating_sub(n)..size,
        };
        if range.is_empty() {
            Err(S3Error::new(
                416,
                "InvalidRange",
                "The requested range is not satisfiable.",
            ))
        } else {
            Ok(range)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        for (text, expected) in [
            ("bytes=0-0", Some(Some(0..1))),
            ("bytes=2-", Some(Some(2..10))),
            ("bytes=2-99", Some(Some(2..10))),
            ("bytes=-3", Some(Some(7..10))),
            ("bytes=-99", Some(Some(0..10))),
            ("bytes=-0", Some(None)),
            ("bytes=10-", Some(None)),
            ("bytes=5-2", None),
            ("bytes=0-1,3-4", None),
            ("items=0-1", None),
        ] {
            let range = parse_range(text).map(|r| r.of(10).ok());
            assert_eq!(range, expected, "{text}");
        }
        for text in ["bytes=0-", "bytes=-1"] {
            assert!(parse_range(text).unwrap().of(0).is_err(), "{text}");
        }
    }
}
