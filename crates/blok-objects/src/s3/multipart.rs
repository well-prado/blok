//! Multipart uploads. A part is a blob of its own, and completing an upload only writes the list
//! of parts: no byte is copied.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, StatusCode, header};
use axum::response::{IntoResponse as _, Response};
use md5::{Digest as _, Md5};

use super::object::{kept_headers, only_if_absent};
use super::{Call, Result, Service, XML_LIMIT, iso, not_implemented, quoted, xml_response};
use crate::blob::hex;
use crate::index::Change;
use crate::model::{Object, Part, Upload};
use crate::xml::{self, Event, tag, wrap};
use crate::{S3Error, keys, now_ms};

const MAX_PARTS: u32 = 10_000;
/// Every part but the last is at least this big, as in S3.
const MIN_PART: u64 = 5 << 20;

pub(super) fn invalid_part() -> S3Error {
    S3Error::new(
        400,
        "InvalidPart",
        "One or more of the specified parts could not be found. The part may not have been uploaded, or the specified entity tag may not match the part's entity tag.",
    )
}

/// The parts a `CompleteMultipartUpload` lists, in order.
fn listed_parts(raw: &[u8]) -> Result<Vec<(u32, String)>> {
    let mut parts: Vec<(u32, String)> = Vec::new();
    for event in xml::parse(raw)? {
        match event {
            Event::Open(name) if name == "Part" => parts.push((0, String::new())),
            Event::Close(name, text) => match (name.as_str(), parts.last_mut()) {
                ("PartNumber", Some(part)) => part.0 = text.trim().parse().unwrap_or(0),
                ("ETag", Some(part)) => {
                    part.1 = text.trim().trim_matches('"').to_ascii_lowercase();
                }
                _ => {}
            },
            Event::Open(_) => {}
        }
    }
    if parts.is_empty() || parts.iter().any(|(n, _)| !(1..=MAX_PARTS).contains(n)) {
        return Err(S3Error::new(
            400,
            "MalformedXML",
            "The list of parts is empty or has an invalid part number.",
        ));
    }
    if parts.is_sorted_by(|a, b| a.0 < b.0) {
        Ok(parts)
    } else {
        Err(S3Error::new(
            400,
            "InvalidPartOrder",
            "The list of parts was not in ascending order.",
        ))
    }
}

/// The size and `ETag` of the object the listed parts make.
fn assemble(listed: &[(u32, String)], uploaded: &[Part]) -> Result<(u64, String)> {
    let parts = listed
        .iter()
        .map(|(number, etag)| {
            uploaded
                .binary_search_by_key(number, |p| p.number)
                .ok()
                .map(|i| &uploaded[i])
                .filter(|p| p.etag == *etag)
                .ok_or_else(invalid_part)
        })
        .collect::<Result<Vec<&Part>>>()?;
    if parts.iter().rev().skip(1).any(|p| p.size < MIN_PART) {
        return Err(S3Error::new(
            400,
            "EntityTooSmall",
            "Your proposed upload is smaller than the minimum allowed size.",
        ));
    }
    let mut md5 = Md5::new();
    for pair in parts
        .iter()
        .flat_map(|p| p.etag.as_bytes().as_chunks::<2>().0)
    {
        let digits = std::str::from_utf8(pair).unwrap_or_default();
        md5.update([u8::from_str_radix(digits, 16).unwrap_or(0)]);
    }
    let md5: [u8; 16] = md5.finalize().into();
    let size = parts.iter().map(|p| p.size).sum();
    Ok((size, format!("{}-{}", hex(&md5), parts.len())))
}

impl Service {
    pub(super) async fn on_upload(
        self: &Arc<Self>,
        call: Call,
        bucket: String,
        key: String,
        body: Body,
    ) -> Result<Response> {
        let method = call.parts.method.clone();
        let Some(id) = call.param("uploadId").map(str::to_owned) else {
            return match method {
                Method::POST => self.start_upload(&call, bucket, key).await,
                _ => Err(not_implemented("This request on uploads")),
            };
        };
        let upload = self
            .index
            .upload(&id)
            .await?
            .filter(|u| u.bucket == bucket && u.key == key)
            .ok_or_else(S3Error::no_upload)?;
        match method {
            Method::PUT => self.put_part(&call, upload, body).await,
            Method::POST => self.complete_upload(&call, upload, body).await,
            Method::DELETE => {
                self.commit(Change::AbortUpload(id)).await?;
                Ok(StatusCode::NO_CONTENT.into_response())
            }
            Method::GET => self.list_parts(&call, upload).await,
            _ => Err(not_implemented("This request on an upload")),
        }
    }

    async fn start_upload(&self, call: &Call, bucket: String, key: String) -> Result<Response> {
        let id = keys::random(24)?;
        let result = tag("Bucket", &bucket) + &tag("Key", &key) + &tag("UploadId", &id);
        self.commit(Change::StartUpload(Upload {
            id,
            bucket,
            key,
            headers: kept_headers(call)?,
            started_ms: now_ms(),
        }))
        .await?;
        Ok(xml_response("InitiateMultipartUploadResult", &result))
    }

    async fn put_part(
        self: &Arc<Self>,
        call: &Call,
        upload: Upload,
        body: Body,
    ) -> Result<Response> {
        call.refuse(&[], &["x-amz-copy-source"])?;
        let number = call
            .param("partNumber")
            .and_then(|n| n.parse::<u32>().ok())
            .filter(|n| (1..=MAX_PARTS).contains(n))
            .ok_or_else(|| {
                S3Error::invalid("Part number must be an integer between 1 and 10000, inclusive.")
            })?;
        let (written, md5) = call.incoming(body)?.store(&self.cluster).await?;
        let etag = hex(&md5);
        let mut part = Part {
            number,
            blob: None,
            size: 0,
            etag: etag.clone(),
            modified_ms: now_ms(),
        };
        self.commit_written(written, |blob| {
            if let Some(blob) = &blob {
                (part.blob, part.size) = (Some(blob.blob.clone()), blob.size);
            }
            Change::PutPart {
                upload: upload.id,
                part,
                blob,
            }
        })
        .await?;
        Ok([(header::ETAG, quoted(&etag))].into_response())
    }

    async fn complete_upload(&self, call: &Call, upload: Upload, body: Body) -> Result<Response> {
        let only_if_absent = only_if_absent(call)?;
        let raw = call.incoming(body)?.read_all(XML_LIMIT).await?;
        let listed = listed_parts(&raw)?;
        let uploaded = self.index.parts(&upload.id, 0, MAX_PARTS).await?;
        let (size, etag) = assemble(&listed, &uploaded)?;
        let result = tag("Location", format!("/{}/{}", upload.bucket, upload.key))
            + &tag("Bucket", &upload.bucket)
            + &tag("Key", &upload.key)
            + &tag("ETag", quoted(&etag));
        self.commit(Change::CompleteUpload {
            upload: upload.id,
            parts: listed,
            object: Box::new(Object {
                bucket: upload.bucket,
                key: upload.key,
                size,
                etag,
                headers: upload.headers,
                modified_ms: now_ms(),
                segments: Vec::new(),
            }),
            only_if_absent,
        })
        .await?;
        Ok(xml_response("CompleteMultipartUploadResult", &result))
    }

    async fn list_parts(&self, call: &Call, upload: Upload) -> Result<Response> {
        let number = |name: &str| call.param(name).and_then(|n| n.parse::<u32>().ok());
        let max = number("max-parts").unwrap_or(1000).clamp(1, 1000);
        let after = number("part-number-marker").unwrap_or(0);
        let mut parts = self.index.parts(&upload.id, after, max + 1).await?;
        let more = parts.len() > max as usize;
        parts.truncate(max as usize);
        let mut out = tag("Bucket", &upload.bucket)
            + &tag("Key", &upload.key)
            + &tag("UploadId", &upload.id)
            + &tag("PartNumberMarker", after)
            + &tag("MaxParts", max)
            + &tag("IsTruncated", more);
        if more && let Some(last) = parts.last() {
            out += &tag("NextPartNumberMarker", last.number);
        }
        for part in &parts {
            let about = tag("PartNumber", part.number)
                + &tag("LastModified", iso(part.modified_ms))
                + &tag("ETag", quoted(&part.etag))
                + &tag("Size", part.size);
            out += &wrap("Part", &about);
        }
        Ok(xml_response("ListPartsResult", &out))
    }
}
