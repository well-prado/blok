//! An S3 client for the tests of `blokctl objects`.
#![allow(dead_code)]

use std::collections::BTreeMap;

use blok_objects::blob::{hex, sha256};
use blok_objects::sigv4::{encode, encode_path, signing_key};
use reqwest::{Method, StatusCode};

/// A small S3 client with its own signer, so that a mistake in the server's is not made twice.
#[derive(Clone)]
pub struct Client {
    pub http: reqwest::Client,
    pub endpoint: String,
    pub access_key: String,
    pub secret: String,
}

pub struct Answer {
    pub status: StatusCode,
    pub headers: reqwest::header::HeaderMap,
    pub body: Vec<u8>,
}

impl Answer {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn header(&self, name: &str) -> &str {
        self.headers.get(name).map_or("", |v| v.to_str().unwrap())
    }

    /// The text of every `<name>` in the answer.
    pub fn all(&self, name: &str) -> Vec<String> {
        let text = self.text();
        text.split(&format!("<{name}>"))
            .skip(1)
            .map(|rest| {
                rest.split("</")
                    .next()
                    .unwrap()
                    .replace("&#34;", "\"")
                    .replace("&quot;", "\"")
            })
            .collect()
    }

    pub fn one(&self, name: &str) -> String {
        self.all(name).first().cloned().unwrap_or_default()
    }

    /// Status and S3 error code.
    pub fn error(&self) -> (u16, String) {
        (self.status.as_u16(), self.one("Code"))
    }

    pub fn ok(self) -> Self {
        assert!(self.status.is_success(), "{} {}", self.status, self.text());
        self
    }
}

pub type Pairs<'a> = &'a [(&'a str, &'a str)];

pub fn hmac(key: &ring::hmac::Key, text: &str) -> String {
    hex(ring::hmac::sign(key, text.as_bytes()).as_ref())
}

impl Client {
    pub fn new(endpoint: &str, access_key: &str, secret: &str) -> Self {
        Self {
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
            endpoint: endpoint.to_owned(),
            access_key: access_key.to_owned(),
            secret: secret.to_owned(),
        }
    }

    pub fn host(&self) -> &str {
        self.endpoint.split("://").nth(1).unwrap()
    }

    pub fn query(pairs: Pairs) -> String {
        let mut pairs: Vec<String> = pairs
            .iter()
            .map(|(n, v)| format!("{}={}", encode(n), encode(v)))
            .collect();
        pairs.sort();
        pairs.join("&")
    }

    /// Headers with the signature, and that signature.
    pub fn sign(
        &self,
        method: &Method,
        path: &str,
        query: Pairs,
        headers: Pairs,
        payload: &str,
    ) -> (BTreeMap<String, String>, String, String) {
        let date = chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
        let mut all: BTreeMap<String, String> = headers
            .iter()
            .map(|(n, v)| ((*n).to_owned(), (*v).to_owned()))
            .collect();
        all.insert("host".into(), self.host().into());
        all.insert("x-amz-date".into(), date.clone());
        all.insert("x-amz-content-sha256".into(), payload.into());
        let names = all.keys().cloned().collect::<Vec<_>>().join(";");
        let lines = all.iter().map(|(n, v)| format!("{n}:{v}\n"));
        let lines = lines.collect::<Vec<_>>().concat();
        let canonical = format!(
            "{method}\n{}\n{}\n{lines}\n{names}\n{payload}",
            encode_path(path),
            Self::query(query)
        );
        let scope = format!("{}/us-east-1/s3/aws4_request", &date[..8]);
        let text = format!(
            "AWS4-HMAC-SHA256\n{date}\n{scope}\n{}",
            hex(&sha256(canonical.as_bytes()))
        );
        let signature = hmac(&signing_key(&self.secret, &date[..8], "us-east-1"), &text);
        let auth = format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={names}, Signature={signature}",
            self.access_key
        );
        all.insert("authorization".into(), auth);
        (all, date, signature)
    }

    pub async fn send(
        &self,
        method: Method,
        path: &str,
        query: Pairs<'_>,
        headers: BTreeMap<String, String>,
        body: Vec<u8>,
    ) -> Answer {
        let url = format!(
            "{}{}?{}",
            self.endpoint,
            encode_path(path),
            Self::query(query)
        );
        let mut request = self
            .http
            .request(method, url.trim_end_matches('?'))
            .body(body);
        for (name, value) in headers.iter().filter(|(n, _)| *n != "host") {
            request = request.header(name, value);
        }
        let answer = request.send().await.unwrap();
        Answer {
            status: answer.status(),
            headers: answer.headers().clone(),
            body: answer.bytes().await.map(|b| b.to_vec()).unwrap_or_default(),
        }
    }

    pub async fn call(
        &self,
        method: Method,
        path: &str,
        query: Pairs<'_>,
        headers: Pairs<'_>,
        body: &[u8],
    ) -> Answer {
        let payload = hex(&sha256(body));
        let (headers, _, _) = self.sign(&method, path, query, headers, &payload);
        self.send(method, path, query, headers, body.to_vec()).await
    }

    pub async fn put(&self, path: &str, body: &[u8]) -> Answer {
        self.call(Method::PUT, path, &[], &[], body).await
    }

    pub async fn get(&self, path: &str) -> Answer {
        self.call(Method::GET, path, &[], &[], b"").await
    }

    pub async fn list(&self, bucket: &str, query: Pairs<'_>) -> Answer {
        let mut all = vec![("list-type", "2")];
        all.extend_from_slice(query);
        self.call(Method::GET, &format!("/{bucket}"), &all, &[], b"")
            .await
            .ok()
    }

    /// A URL signed in its query, `date` as given.
    pub fn presign(
        &self,
        method: &str,
        path: &str,
        date: &str,
        expires: &str,
        more: Pairs,
    ) -> String {
        let scope = format!("{}/us-east-1/s3/aws4_request", &date[..8]);
        let credential = format!("{}/{scope}", self.access_key);
        let mut pairs = vec![
            ("X-Amz-Algorithm", "AWS4-HMAC-SHA256"),
            ("X-Amz-Credential", &credential),
            ("X-Amz-Date", date),
            ("X-Amz-Expires", expires),
            ("X-Amz-SignedHeaders", "host"),
        ];
        pairs.extend_from_slice(more);
        let query = Self::query(&pairs);
        let canonical = format!(
            "{method}\n{}\n{query}\nhost:{}\n\nhost\nUNSIGNED-PAYLOAD",
            encode_path(path),
            self.host()
        );
        let text = format!(
            "AWS4-HMAC-SHA256\n{date}\n{scope}\n{}",
            hex(&sha256(canonical.as_bytes()))
        );
        let signature = hmac(&signing_key(&self.secret, &date[..8], "us-east-1"), &text);
        format!(
            "{}{}?{query}&X-Amz-Signature={signature}",
            self.endpoint,
            encode_path(path)
        )
    }
}

/// Bytes that differ from block to block.
pub fn bytes(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut out = Vec::with_capacity(len + 8);
    while out.len() < len {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        out.extend_from_slice(&x.to_le_bytes());
    }
    out.truncate(len);
    out
}

pub fn md5_hex(bytes: &[u8]) -> String {
    use md5::Digest as _;
    hex(&md5::Md5::digest(bytes))
}
