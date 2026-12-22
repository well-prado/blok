//! AWS Signature Version 4: who sent a request, in the `Authorization` header or in the query of
//! a presigned URL. <https://docs.aws.amazon.com/AmazonS3/latest/API/sig-v4-authenticating-requests.html>

use std::fmt::Write as _;

use axum::http::request::Parts;
use chrono::{DateTime, NaiveDateTime, Utc};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use ring::hmac;
use subtle::ConstantTimeEq as _;

use crate::S3Error;
use crate::blob::{hex, sha256};
use crate::chunked::ChunkSigner;

const ALGORITHM: &str = "AWS4-HMAC-SHA256";
/// How far the client's clock may be off.
const SKEW_S: i64 = 15 * 60;
/// The longest a presigned URL lives.
const MAX_EXPIRES_S: i64 = 7 * 24 * 3600;

const KEEP: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');
const KEEP_PATH: &AsciiSet = &KEEP.remove(b'/');

/// A decoded query, in the order it came.
pub type Query = Vec<(String, String)>;

/// Percent-decodes a path or a query's part.
pub fn decode(text: &str) -> Result<String, S3Error> {
    percent_decode_str(text)
        .decode_utf8()
        .map(std::borrow::Cow::into_owned)
        .map_err(|_| S3Error::new(400, "InvalidURI", "The URI is not UTF-8."))
}

pub fn parse_query(raw: &str) -> Result<Query, S3Error> {
    raw.split('&')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let (name, value) = part.split_once('=').unwrap_or((part, ""));
            Ok((decode(name)?, decode(value)?))
        })
        .collect()
}

/// The value of `name` in a query.
pub fn param<'a>(query: &'a Query, name: &str) -> Option<&'a str> {
    query
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, v)| v.as_str())
}

/// URI-encodes as S3 signs it.
pub fn encode(text: &str) -> String {
    utf8_percent_encode(text, KEEP).to_string()
}

pub fn encode_path(text: &str) -> String {
    utf8_percent_encode(text, KEEP_PATH).to_string()
}

/// Compares two signatures in constant time.
pub(crate) fn same(a: &str, b: &str) -> bool {
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

pub(crate) fn mismatch() -> S3Error {
    S3Error::new(
        403,
        "SignatureDoesNotMatch",
        "The request signature we calculated does not match the signature you provided.",
    )
}

/// The key that signs a day's requests.
pub fn signing_key(secret: &str, day: &str, region: &str) -> hmac::Key {
    let mut key = hmac::Key::new(hmac::HMAC_SHA256, format!("AWS4{secret}").as_bytes());
    for part in [day, region, "s3", "aws4_request"] {
        key = hmac::Key::new(
            hmac::HMAC_SHA256,
            hmac::sign(&key, part.as_bytes()).as_ref(),
        );
    }
    key
}

/// A signature as the request carries it, not checked yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claim {
    pub access_key: String,
    day: String,
    region: String,
    date: String,
    signed_headers: Vec<String>,
    signature: String,
    /// `x-amz-content-sha256`; a presigned URL signs `UNSIGNED-PAYLOAD`.
    pub payload: String,
    presigned: bool,
}

fn bad_auth(why: &str) -> S3Error {
    S3Error::new(400, "AuthorizationHeaderMalformed", why.to_owned())
}

fn header<'a>(parts: &'a Parts, name: &str) -> Option<&'a str> {
    parts.headers.get(name).and_then(|v| v.to_str().ok())
}

impl Claim {
    /// Reads it from the request and checks its form, its dates and what it covers.
    pub fn read(parts: &Parts, query: &Query, now: DateTime<Utc>) -> Result<Self, S3Error> {
        let claim = if param(query, "X-Amz-Signature").is_some() {
            Self::from_query(query, now)?
        } else if let Some(auth) = header(parts, "authorization") {
            Self::from_header(parts, auth, now)?
        } else {
            return Err(S3Error::denied("Access Denied. Sign the request."));
        };
        if !claim.date.starts_with(&claim.day) {
            return Err(bad_auth("The credential's date is not the request's."));
        }
        let covers = |name: &str| claim.signed_headers.iter().any(|h| h == name);
        let uncovered = parts
            .headers
            .keys()
            .map(axum::http::HeaderName::as_str)
            .find(|n| {
                n.starts_with("x-amz-")
                    && !covers(n)
                    && !(claim.presigned && *n == "x-amz-content-sha256")
            });
        if !covers("host") || uncovered.is_some() {
            return Err(S3Error::denied(
                "There were headers present in the request which were not signed.",
            ));
        }
        Ok(claim)
    }

    fn from_header(parts: &Parts, auth: &str, now: DateTime<Utc>) -> Result<Self, S3Error> {
        let fields = auth.strip_prefix(ALGORITHM).ok_or_else(|| {
            S3Error::new(
                400,
                "InvalidRequest",
                "The authorization mechanism is not supported. Use AWS4-HMAC-SHA256.",
            )
        })?;
        let field = |name: &str| {
            fields
                .split(',')
                .find_map(|f| f.trim().strip_prefix(name)?.strip_prefix('='))
                .ok_or_else(|| bad_auth(&format!("The Authorization header has no {name}.")))
        };
        let date = header(parts, "x-amz-date")
            .ok_or_else(|| S3Error::denied("The request has no x-amz-date header."))?;
        let sent = parse_date(date)?;
        if (now - sent).num_seconds().abs() > SKEW_S {
            return Err(S3Error::new(
                403,
                "RequestTimeTooSkewed",
                "The difference between the request time and the server's time is too large.",
            ));
        }
        let payload = header(parts, "x-amz-content-sha256").ok_or_else(|| {
            S3Error::new(
                400,
                "InvalidRequest",
                "Missing required header for this request: x-amz-content-sha256",
            )
        })?;
        Self::build(
            field("Credential")?,
            field("SignedHeaders")?,
            field("Signature")?,
            date,
            payload,
            false,
        )
    }

    fn from_query(query: &Query, now: DateTime<Utc>) -> Result<Self, S3Error> {
        let bad = |why: String| S3Error::new(400, "AuthorizationQueryParametersError", why);
        let field =
            |name: &str| param(query, name).ok_or_else(|| bad(format!("The query has no {name}.")));
        if field("X-Amz-Algorithm")? != ALGORITHM {
            return Err(bad("X-Amz-Algorithm must be AWS4-HMAC-SHA256.".to_owned()));
        }
        let expires = field("X-Amz-Expires")?
            .parse::<i64>()
            .ok()
            .filter(|s| (1..=MAX_EXPIRES_S).contains(s))
            .ok_or_else(|| bad("X-Amz-Expires must be 1 to 604800 seconds.".to_owned()))?;
        let date = field("X-Amz-Date")?;
        let age = (now - parse_date(date)?).num_seconds();
        if age < -SKEW_S {
            return Err(S3Error::denied("Request is not valid yet."));
        }
        if age > expires {
            return Err(S3Error::denied("Request has expired."));
        }
        Self::build(
            field("X-Amz-Credential")?,
            field("X-Amz-SignedHeaders")?,
            field("X-Amz-Signature")?,
            date,
            "UNSIGNED-PAYLOAD",
            true,
        )
    }

    fn build(
        credential: &str,
        signed_headers: &str,
        signature: &str,
        date: &str,
        payload: &str,
        presigned: bool,
    ) -> Result<Self, S3Error> {
        let scope: Vec<&str> = credential.split('/').collect();
        let [access_key, day, region, "s3", "aws4_request"] = scope[..] else {
            return Err(bad_auth(
                "The credential must be <key>/<date>/<region>/s3/aws4_request.",
            ));
        };
        Ok(Self {
            access_key: access_key.to_owned(),
            day: day.to_owned(),
            region: region.to_owned(),
            date: date.to_owned(),
            signed_headers: signed_headers
                .split(';')
                .map(str::to_ascii_lowercase)
                .collect(),
            signature: signature.to_owned(),
            payload: payload.to_owned(),
            presigned,
        })
    }

    fn scope(&self) -> String {
        format!("{}/{}/s3/aws4_request", self.day, self.region)
    }

    /// Checks the signature with the key's secret. Answers what signs the chunks of the body.
    pub fn verify(
        &self,
        parts: &Parts,
        path: &str,
        query: &Query,
        secret: &str,
    ) -> Result<ChunkSigner, S3Error> {
        let mut pairs: Vec<(String, String)> = query
            .iter()
            .filter(|(name, _)| !(self.presigned && name == "X-Amz-Signature"))
            .map(|(name, value)| (encode(name), encode(value)))
            .collect();
        pairs.sort();
        let query: Vec<String> = pairs.iter().map(|(n, v)| format!("{n}={v}")).collect();
        let mut headers = String::new();
        for name in &self.signed_headers {
            let values: Vec<String> = parts
                .headers
                .get_all(name)
                .iter()
                .map(|v| {
                    let text = String::from_utf8_lossy(v.as_bytes());
                    text.split_ascii_whitespace().collect::<Vec<_>>().join(" ")
                })
                .collect();
            let _ = writeln!(headers, "{name}:{}", values.join(","));
        }
        let canonical = format!(
            "{}\n{}\n{}\n{headers}\n{}\n{}",
            parts.method,
            encode_path(path),
            query.join("&"),
            self.signed_headers.join(";"),
            self.payload,
        );
        let text = format!(
            "{ALGORITHM}\n{}\n{}\n{}",
            self.date,
            self.scope(),
            hex(&sha256(canonical.as_bytes()))
        );
        let key = signing_key(secret, &self.day, &self.region);
        let expected = hex(hmac::sign(&key, text.as_bytes()).as_ref());
        if !same(&expected, &self.signature) {
            return Err(mismatch());
        }
        Ok(ChunkSigner {
            key,
            date: self.date.clone(),
            scope: self.scope(),
            previous: expected,
        })
    }
}

fn parse_date(text: &str) -> Result<DateTime<Utc>, S3Error> {
    NaiveDateTime::parse_from_str(text, "%Y%m%dT%H%M%SZ")
        .map(|d| d.and_utc())
        .map_err(|_| S3Error::denied("x-amz-date must look like 20130524T000000Z."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::Request;

    const SECRET: &str = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";

    fn at(text: &str) -> DateTime<Utc> {
        parse_date(text).unwrap()
    }

    /// The GET example of the S3 documentation.
    #[test]
    fn the_documented_header_signature() {
        let empty = hex(&sha256(b""));
        let request = |range: &str| {
            Request::get("/test.txt")
                .header("host", "examplebucket.s3.amazonaws.com")
                .header("range", range)
                .header("x-amz-content-sha256", &empty)
                .header("x-amz-date", "20130524T000000Z")
                .header("authorization", "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request,SignedHeaders=host;range;x-amz-content-sha256;x-amz-date,Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41")
                .body(())
                .unwrap()
                .into_parts()
                .0
        };
        let parts = request("bytes=0-9");
        let claim = Claim::read(&parts, &vec![], at("20130524T001000Z")).unwrap();
        assert_eq!(claim.access_key, "AKIAIOSFODNN7EXAMPLE");
        claim.verify(&parts, "/test.txt", &vec![], SECRET).unwrap();
        for (parts, path, secret) in [
            (request("bytes=0-9"), "/other.txt", SECRET),
            (request("bytes=0-99"), "/test.txt", SECRET),
            (request("bytes=0-9"), "/test.txt", "another"),
        ] {
            let err = claim.verify(&parts, path, &vec![], secret).unwrap_err();
            assert_eq!(err.code, "SignatureDoesNotMatch");
        }
        let late = Claim::read(&parts, &vec![], at("20130524T001600Z")).unwrap_err();
        assert_eq!(late.code, "RequestTimeTooSkewed");
    }

    /// The presigned URL example of the S3 documentation.
    #[test]
    fn the_documented_presigned_url() {
        let uri = "/test.txt?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKIAIOSFODNN7EXAMPLE%2F20130524%2Fus-east-1%2Fs3%2Faws4_request&X-Amz-Date=20130524T000000Z&X-Amz-Expires=86400&X-Amz-SignedHeaders=host&X-Amz-Signature=aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404";
        let request = Request::get(uri).header("host", "examplebucket.s3.amazonaws.com");
        let parts = request.body(()).unwrap().into_parts().0;
        let query = parse_query(parts.uri.query().unwrap()).unwrap();
        let claim = Claim::read(&parts, &query, at("20130524T230000Z")).unwrap();
        claim.verify(&parts, "/test.txt", &query, SECRET).unwrap();
        let expired = Claim::read(&parts, &query, at("20130525T000001Z")).unwrap_err();
        assert_eq!(expired.message, "Request has expired.");
    }

    #[test]
    fn an_unsigned_amz_header_is_refused() {
        let parts = Request::get("/b/k")
            .header("host", "h")
            .header("x-amz-date", "20130524T000000Z")
            .header("x-amz-content-sha256", "UNSIGNED-PAYLOAD")
            .header("x-amz-copy-source", "/other/key")
            .header("authorization", "AWS4-HMAC-SHA256 Credential=K/20130524/r/s3/aws4_request, SignedHeaders=host;x-amz-content-sha256;x-amz-date, Signature=00")
            .body(())
            .unwrap()
            .into_parts()
            .0;
        let err = Claim::read(&parts, &vec![], at("20130524T000000Z")).unwrap_err();
        assert_eq!(err.code, "AccessDenied");
    }
}
