//! Requests on a bucket, and the list of buckets.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse as _, Response};
use futures::StreamExt as _;

use super::{Call, Result, Service, XML_LIMIT, iso, not_implemented, xml_response};
use crate::index::Change;
use crate::model::Bucket;
use crate::xml::{self, Event, tag};
use crate::{S3Error, now_ms};

/// Configurations a bucket has in S3 and not here.
const SETTINGS: [&str; 17] = [
    "accelerate",
    "acl",
    "analytics",
    "cors",
    "encryption",
    "inventory",
    "lifecycle",
    "logging",
    "metrics",
    "notification",
    "object-lock",
    "policy",
    "replication",
    "requestPayment",
    "tagging",
    "versions",
    "website",
];

/// S3's rules: 3 to 63 of `a-z0-9.-`, starting and ending with a letter or digit, no `..`, not an
/// IP address.
pub fn valid_name(name: &str) -> bool {
    let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    let bytes = name.as_bytes();
    (3..=63).contains(&bytes.len())
        && bytes.iter().all(|b| plain(*b) || matches!(b, b'.' | b'-'))
        && bytes.first().is_some_and(|b| plain(*b))
        && bytes.last().is_some_and(|b| plain(*b))
        && !name.contains("..")
        && name.parse::<std::net::Ipv4Addr>().is_err()
}

impl Service {
    pub(super) async fn list_buckets(&self, call: &Call) -> Result<Response> {
        let buckets = self.index.buckets().await?;
        let items: String = buckets
            .iter()
            .filter(|b| call.who.reaches(&b.name))
            .map(|b| {
                format!(
                    "<Bucket>{}{}</Bucket>",
                    tag("Name", &b.name),
                    tag("CreationDate", iso(b.created_ms))
                )
            })
            .collect();
        let owner = format!(
            "<Owner>{}{}</Owner>",
            tag("ID", "blok"),
            tag("DisplayName", "blok")
        );
        Ok(xml_response(
            "ListAllMyBucketsResult",
            &format!("{owner}<Buckets>{items}</Buckets>"),
        ))
    }

    /// Fails when there is no such bucket.
    pub(super) async fn known_bucket(&self, bucket: &str) -> Result<Bucket> {
        self.index
            .bucket(bucket)
            .await?
            .ok_or_else(S3Error::no_bucket)
    }

    pub(super) async fn on_bucket(
        self: &Arc<Self>,
        call: Call,
        bucket: String,
        body: Body,
    ) -> Result<Response> {
        call.refuse(&SETTINGS, &["x-amz-bucket-object-lock-enabled"])?;
        match call.parts.method {
            Method::PUT => {
                call.refuse(&["versioning"], &[])?;
                self.create_bucket(&call, bucket).await
            }
            Method::HEAD => {
                self.known_bucket(&bucket).await?;
                Ok(StatusCode::OK.into_response())
            }
            Method::DELETE => {
                if call.who.buckets.is_some() {
                    return Err(S3Error::denied("This key may not delete buckets."));
                }
                self.commit(Change::DeleteBucket(bucket)).await?;
                Ok(StatusCode::NO_CONTENT.into_response())
            }
            Method::GET if call.param("location").is_some() => {
                self.known_bucket(&bucket).await?;
                // us-east-1 is written as nothing, as S3 does.
                let region = match self.options.region.as_str() {
                    "us-east-1" => "",
                    region => region,
                };
                Ok(xml_response("LocationConstraint", &xml::escape(region)))
            }
            // Never versioned, which S3 answers with an empty configuration.
            Method::GET if call.param("versioning").is_some() => {
                self.known_bucket(&bucket).await?;
                Ok(xml_response("VersioningConfiguration", ""))
            }
            Method::GET => {
                call.refuse(&["uploads"], &[])?;
                self.list_objects(&call, &bucket).await
            }
            Method::POST if call.param("delete").is_some() => {
                self.delete_objects(&call, &bucket, body).await
            }
            _ => Err(not_implemented("This request on a bucket")),
        }
    }

    async fn create_bucket(&self, call: &Call, name: String) -> Result<Response> {
        if call.who.buckets.is_some() {
            return Err(S3Error::denied("This key may not create buckets."));
        }
        if !valid_name(&name) {
            return Err(S3Error::new(
                400,
                "InvalidBucketName",
                "The specified bucket is not valid.",
            ));
        }
        let location = format!("/{name}");
        self.commit(Change::CreateBucket(Bucket {
            name,
            created_ms: now_ms(),
        }))
        .await?;
        Ok([("location", location)].into_response())
    }

    /// `POST /<bucket>?delete`: up to 1000 keys.
    async fn delete_objects(&self, call: &Call, bucket: &str, body: Body) -> Result<Response> {
        self.known_bucket(bucket).await?;
        let raw = call.incoming(body)?.read_all(XML_LIMIT).await?;
        let (mut keys, mut quiet) = (Vec::new(), false);
        for event in xml::parse(&raw)? {
            match event {
                Event::Close(name, text) if name == "Key" => keys.push(text),
                Event::Close(name, text) if name == "Quiet" => quiet = text.trim() == "true",
                Event::Open(name) if name == "VersionId" => {
                    return Err(not_implemented("VersionId"));
                }
                _ => {}
            }
        }
        if keys.is_empty() || keys.len() > 1000 {
            return Err(S3Error::new(
                400,
                "MalformedXML",
                "A Delete request names 1 to 1000 keys.",
            ));
        }
        let results: Vec<(String, Result<()>)> = futures::stream::iter(keys)
            .map(|key| async move {
                let done = self
                    .commit(Change::DeleteObject {
                        bucket: bucket.to_owned(),
                        key: key.clone(),
                    })
                    .await;
                (key, done)
            })
            .buffered(64)
            .collect()
            .await;
        let mut out = String::new();
        for (key, result) in results {
            match result {
                Ok(()) if quiet => {}
                Ok(()) => out.push_str(&format!("<Deleted>{}</Deleted>", tag("Key", key))),
                Err(e) => out.push_str(&format!(
                    "<Error>{}{}{}</Error>",
                    tag("Key", key),
                    tag("Code", e.code),
                    tag("Message", e.message)
                )),
            }
        }
        Ok(xml_response("DeleteResult", &out))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn bucket_names() {
        for good in ["abc", "my-bucket.v2", "0a0"] {
            assert!(super::valid_name(good), "{good}");
        }
        for bad in [
            "ab", "Abc", "-ab", "ab-", "a..b", "a_b", "10.0.0.1", "../x", "a/b", "-",
        ] {
            assert!(!super::valid_name(bad), "{bad}");
        }
    }
}
