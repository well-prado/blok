//! The S3 subset of `blokctl objects` (CLOUD-18), asked for as a client does, over HTTP.
//!
//! `cases` holds what a client may count on. It runs against a store in this process and, with
//! `BLOK_S3_PARITY_ENDPOINT` (and `_ACCESS_KEY`, `_SECRET_KEY`), against another S3 server:
//! `scripts/s3-parity.sh` runs it against `MinIO`. The rest is about BLOK's own store: corrupt
//! disks, replicas that go away, access keys, collection, backup.
#![cfg(unix)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::cognitive_complexity
)]
// Bodies are megabytes: `assert!(a == b)`, so that a failure does not print them.
#![allow(unknown_lints, clippy::assert_is_empty, clippy::manual_assert_eq)]

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use blok_objects::backup;
use blok_objects::blob::{BLOCK, hex, sha256};
use blok_objects::cluster::{Cluster, Member};
use blok_objects::index::ObjectIndex;
use blok_objects::keys::RootKey;
use blok_objects::local::LocalStore;
use blok_objects::maintenance::{Maintenance, Schedule};
use blok_objects::model::Credential;
use blok_objects::remote::RemoteReplica;
use blok_objects::replica_api;
use blok_objects::s3::{self, Options, Service};
use blok_objects::sigv4::{encode_path, signing_key};
use blok_store_sql::SqlObjects;
use reqwest::Method;
use tokio::net::TcpListener;

#[path = "support/s3.rs"]
mod client;
use client::{Client, Pairs, bytes, hmac, md5_hex};

const ROOT: &str = "a-root-key-for-tests-of-32-characters-or-more";

async fn objects(s3: &Client, b: &str) {
    // Sizes around the block's, and the empty object.
    for size in [0, 1, 1000, BLOCK - 1, BLOCK, BLOCK + 1, 3 * BLOCK + 17] {
        let body = bytes(size, size as u64);
        let key = format!("/{b}/sizes/{size}");
        let put = s3.put(&key, &body).await.ok();
        let etag = format!("\"{}\"", md5_hex(&body));
        assert_eq!(put.header("etag"), etag);
        let got = s3.get(&key).await.ok();
        assert!(got.body == body, "size {size}");
        assert_eq!(got.header("etag"), etag);
        let head = s3.call(Method::HEAD, &key, &[], &[], b"").await.ok();
        assert_eq!(head.header("content-length"), size.to_string());
        assert_eq!(head.body.len(), 0);
    }
    // Headers and metadata come back; the last write wins.
    let key = format!("/{b}/a folder/ünï+cödé &=?#%25.txt");
    let kept = [
        ("cache-control", "max-age=60"),
        ("content-disposition", "attachment; filename=\"x.txt\""),
        ("content-type", "text/plain; charset=utf-8"),
        ("x-amz-meta-owner", "wellington"),
    ];
    s3.put(&key, b"old").await.ok();
    s3.call(Method::PUT, &key, &[], &kept, b"new").await.ok();
    let got = s3.get(&key).await.ok();
    assert_eq!(got.body, b"new");
    for (name, value) in kept {
        assert_eq!(got.header(name), value);
    }
    // Deleting twice is fine; reading then is not.
    for _ in 0..2 {
        let gone = s3.call(Method::DELETE, &key, &[], &[], b"").await;
        assert_eq!(gone.status, 204);
    }
    assert_eq!(s3.get(&key).await.error(), (404, "NoSuchKey".into()));
    let head = s3.call(Method::HEAD, &key, &[], &[], b"").await;
    assert_eq!(head.status, 404);
    assert_eq!(
        s3.get("/no-such-bucket-here/k").await.error(),
        (404, "NoSuchBucket".into())
    );
    assert_eq!(
        s3.put("/no-such-bucket-here/k", b"x").await.error(),
        (404, "NoSuchBucket".into())
    );
}

async fn ranges_and_conditions(s3: &Client, b: &str) {
    let body = bytes(2 * BLOCK + 100, 5);
    let key = format!("/{b}/range");
    let etag = s3.put(&key, &body).await.ok().header("etag").to_owned();
    let n = body.len();
    for (range, from, to) in [
        ("bytes=0-0".to_owned(), 0, 1),
        (
            format!("bytes={}-{}", BLOCK - 1, BLOCK),
            BLOCK - 1,
            BLOCK + 1,
        ),
        (format!("bytes={}-", 2 * BLOCK), 2 * BLOCK, n),
        ("bytes=-10".to_owned(), n - 10, n),
        (format!("bytes=5-{}", n * 2), 5, n),
    ] {
        let got = s3
            .call(Method::GET, &key, &[], &[("range", &range)], b"")
            .await;
        assert_eq!(got.status, 206, "{range}");
        assert!(got.body == body[from..to], "{range}");
        assert_eq!(
            got.header("content-range"),
            format!("bytes {from}-{}/{n}", to - 1)
        );
    }
    let past = format!("bytes={n}-");
    let got = s3
        .call(Method::GET, &key, &[], &[("range", &past)], b"")
        .await;
    assert_eq!(got.error(), (416, "InvalidRange".into()));

    let old = "Mon, 01 Jan 2001 00:00:00 GMT";
    for (name, value, status) in [
        ("if-match", etag.as_str(), 200),
        ("if-match", "\"0123\"", 412),
        ("if-none-match", etag.as_str(), 304),
        ("if-none-match", "\"0123\"", 200),
        ("if-modified-since", old, 200),
        ("if-unmodified-since", old, 412),
    ] {
        let got = s3.call(Method::GET, &key, &[], &[(name, value)], b"").await;
        assert_eq!(got.status, status, "{name}: {value}");
    }
    let once = format!("/{b}/once");
    for (status, body) in [(200, "first"), (412, "second")] {
        let put = s3
            .call(
                Method::PUT,
                &once,
                &[],
                &[("if-none-match", "*")],
                body.as_bytes(),
            )
            .await;
        assert_eq!(put.status, status);
    }
    assert_eq!(s3.get(&once).await.ok().body, b"first");
}

async fn listing(s3: &Client, b: &str) {
    let keys = ["a.txt", "b/1", "b/2", "b/c/3", "b0", "d/é", "z"];
    for key in keys {
        s3.put(&format!("/{b}/{key}"), key.as_bytes()).await.ok();
    }
    let all = s3.list(b, &[]).await;
    assert_eq!(all.all("Key"), keys);
    assert_eq!(all.one("KeyCount"), "7");
    assert_eq!(all.one("IsTruncated"), "false");
    assert_eq!(all.one("Size"), "5");
    assert_eq!(all.one("ETag"), format!("\"{}\"", md5_hex(b"a.txt")));

    // A page at a time, with folders: each key and each folder once.
    for size in ["1", "2", "3", "7"] {
        let (mut seen, mut token) = (Vec::new(), None::<String>);
        loop {
            let mut query = vec![("delimiter", "/"), ("max-keys", size)];
            if let Some(token) = &token {
                query.push(("continuation-token", token));
            }
            let page = s3.list(b, &query).await;
            // `Prefix` is also in the head of the answer.
            seen.extend(page.all("Key"));
            seen.extend(page.all("Prefix").into_iter().filter(|p| !p.is_empty()));
            if page.one("IsTruncated") == "false" {
                break;
            }
            token = Some(page.one("NextContinuationToken"));
        }
        seen.sort();
        assert_eq!(seen, ["a.txt", "b/", "b0", "d/", "z"], "pages of {size}");
    }
    let inside = s3.list(b, &[("prefix", "b/"), ("delimiter", "/")]).await;
    assert_eq!(inside.all("Key"), ["b/1", "b/2"]);
    assert_eq!(inside.all("Prefix"), ["b/", "b/c/"]);
    assert_eq!(
        s3.list(b, &[("start-after", "b/2")]).await.all("Key"),
        keys[3..]
    );
    assert!(
        s3.list(b, &[("prefix", "nothing")])
            .await
            .all("Key")
            .is_empty()
    );
    let encoded = s3
        .list(b, &[("prefix", "d/"), ("encoding-type", "url")])
        .await;
    assert_eq!(encoded.one("Key"), "d/%C3%A9");

    // Deleted together.
    let objects = keys
        .iter()
        .map(|k| format!("<Object><Key>{k}</Key></Object>"))
        .collect::<Vec<_>>()
        .concat();
    let body = format!("<Delete><Quiet>false</Quiet>{objects}</Delete>");
    let sum = md5_base64(body.as_bytes());
    let gone = s3
        .call(
            Method::POST,
            &format!("/{b}"),
            &[("delete", "")],
            &[("content-md5", &sum)],
            body.as_bytes(),
        )
        .await
        .ok();
    assert_eq!(gone.all("Deleted").len(), keys.len());
    assert!(s3.list(b, &[]).await.all("Key").is_empty());
}

fn md5_base64(bytes: &[u8]) -> String {
    use base64::Engine as _;
    use md5::Digest as _;
    base64::engine::general_purpose::STANDARD.encode(md5::Md5::digest(bytes))
}

fn complete(parts: &[(u32, String)]) -> Vec<u8> {
    let parts = parts
        .iter()
        .map(|(n, etag)| format!("<Part><PartNumber>{n}</PartNumber><ETag>{etag}</ETag></Part>"))
        .collect::<Vec<_>>()
        .concat();
    format!("<CompleteMultipartUpload>{parts}</CompleteMultipartUpload>").into_bytes()
}

async fn start(s3: &Client, key: &str, headers: Pairs<'_>) -> String {
    s3.call(Method::POST, key, &[("uploads", "")], headers, b"")
        .await
        .ok()
        .one("UploadId")
}

async fn multipart(s3: &Client, b: &str) {
    const PART: usize = 5 << 20;
    let key = format!("/{b}/big file");
    let body = bytes(2 * PART + 123, 9);
    let id = start(
        s3,
        &key,
        &[("content-type", "video/mp4"), ("x-amz-meta-n", "3")],
    )
    .await;
    let mut parts = Vec::new();
    // Out of order, and one sent twice.
    for number in [3, 1, 2, 2] {
        let from = (number - 1) * PART;
        let piece = &body[from..body.len().min(from + PART)];
        let number = number.to_string();
        let query = [("partNumber", number.as_str()), ("uploadId", id.as_str())];
        let put = s3.call(Method::PUT, &key, &query, &[], piece).await.ok();
        parts.push((number.parse().unwrap(), put.header("etag").to_owned()));
    }
    parts.pop();
    let up = [("uploadId", id.as_str())];
    assert_eq!(
        s3.get(&key).await.status,
        404,
        "not there before it is complete"
    );
    let listed = s3.call(Method::GET, &key, &up, &[], b"").await.ok();
    assert_eq!(listed.all("PartNumber"), ["1", "2", "3"]);

    let wrong = s3
        .call(Method::POST, &key, &up, &[], &complete(&parts))
        .await;
    assert_eq!(wrong.error(), (400, "InvalidPartOrder".into()));
    parts.sort();
    let mut missing = parts.clone();
    missing.push((4, "\"d41d8cd98f00b204e9800998ecf8427e\"".into()));
    let wrong = s3
        .call(Method::POST, &key, &up, &[], &complete(&missing))
        .await;
    assert_eq!(wrong.error(), (400, "InvalidPart".into()));

    let done = s3
        .call(Method::POST, &key, &up, &[], &complete(&parts))
        .await
        .ok();
    assert!(done.one("ETag").ends_with("-3\""), "{}", done.text());
    let got = s3.get(&key).await.ok();
    assert!(got.body == body);
    assert_eq!(got.header("content-type"), "video/mp4");
    assert_eq!(got.header("x-amz-meta-n"), "3");
    // Across the seam of two parts.
    let range = format!("bytes={}-{}", PART - 3, PART + 3);
    let seam = s3
        .call(Method::GET, &key, &[], &[("range", &range)], b"")
        .await;
    assert!(seam.body == body[PART - 3..PART + 4]);

    // Copied, then the first one is replaced: the copy keeps its bytes.
    let copy = format!("/{b}/copy");
    let source = encode_path(&key);
    let copied = s3
        .call(
            Method::PUT,
            &copy,
            &[],
            &[("x-amz-copy-source", &source)],
            b"",
        )
        .await
        .ok();
    // S3 and MinIO give the copy an ETag of its own; BLOK keeps the first one's.
    let head = s3.call(Method::HEAD, &copy, &[], &[], b"").await.ok();
    assert_eq!(copied.one("ETag"), head.header("etag"));
    s3.put(&key, b"small").await.ok();
    assert!(s3.get(&copy).await.ok().body == body);
    assert_eq!(s3.get(&copy).await.header("content-type"), "video/mp4");
    let replace = [
        ("content-type", "text/plain"),
        ("x-amz-copy-source", source.as_str()),
        ("x-amz-metadata-directive", "REPLACE"),
    ];
    s3.call(Method::PUT, &copy, &[], &replace, b"").await.ok();
    let got = s3.get(&copy).await.ok();
    assert_eq!(
        (got.body.as_slice(), got.header("content-type")),
        (&b"small"[..], "text/plain")
    );

    // Too small a part that is not the last, and an upload given up.
    let id = start(s3, &key, &[]).await;
    let mut parts = Vec::new();
    for number in ["1", "2"] {
        let query = [("partNumber", number), ("uploadId", id.as_str())];
        let put = s3.call(Method::PUT, &key, &query, &[], b"tiny").await.ok();
        parts.push((number.parse().unwrap(), put.header("etag").to_owned()));
    }
    let up = [("uploadId", id.as_str())];
    let small = s3
        .call(Method::POST, &key, &up, &[], &complete(&parts))
        .await;
    assert_eq!(small.error(), (400, "EntityTooSmall".into()));
    assert_eq!(
        s3.call(Method::DELETE, &key, &up, &[], b"").await.status,
        204
    );
    let gone = s3
        .call(Method::POST, &key, &up, &[], &complete(&parts))
        .await;
    assert_eq!(gone.error(), (404, "NoSuchUpload".into()));
    assert_eq!(s3.get(&key).await.ok().body, b"small");
}

async fn signatures(s3: &Client, b: &str) {
    let key = format!("/{b}/signed/a b.txt");
    let now = chrono::Utc::now();
    let date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let http = &s3.http;
    // What a browser does with a presigned URL.
    let url = s3.presign("PUT", &key, &date, "60", &[]);
    let put = http
        .put(&url)
        .header("content-type", "text/css")
        .body("a{}")
        .send()
        .await
        .unwrap();
    assert_eq!(put.status(), 200);
    let more = [(
        "response-content-disposition",
        "attachment; filename=\"a.css\"",
    )];
    let url = s3.presign("GET", &key, &date, "60", &more);
    let got = http.get(&url).send().await.unwrap();
    assert_eq!(got.headers()["content-type"], "text/css");
    assert_eq!(got.headers()["content-disposition"], more[0].1);
    assert_eq!(got.text().await.unwrap(), "a{}");

    let status = |request: reqwest::RequestBuilder| async {
        request.send().await.unwrap().status().as_u16()
    };
    // For another method, another key, longer than signed, or too late.
    assert_eq!(status(http.delete(&url)).await, 403);
    assert_eq!(status(http.get(url.replace("a%20b", "a%20c"))).await, 403);
    assert_eq!(
        status(http.get(url.replace("Expires=60", "Expires=600"))).await,
        403
    );
    let past = (now - chrono::Duration::seconds(120))
        .format("%Y%m%dT%H%M%SZ")
        .to_string();
    assert_eq!(
        status(http.get(s3.presign("GET", &key, &past, "60", &[]))).await,
        403
    );
    assert_eq!(
        status(http.get(format!("{}{}", s3.endpoint, encode_path(&key)))).await,
        403
    );

    let wrong = Client {
        secret: "not-the-secret-of-this-key".into(),
        ..s3.clone()
    };
    assert_eq!(
        wrong.get(&key).await.error(),
        (403, "SignatureDoesNotMatch".into())
    );
    let nobody = Client {
        access_key: "NOBODY00000000000000".into(),
        ..s3.clone()
    };
    assert_eq!(
        nobody.get(&key).await.error(),
        (403, "InvalidAccessKeyId".into())
    );

    // A body that is not the one signed leaves the object as it was.
    let (headers, _, _) = s3.sign(
        &Method::PUT,
        &key,
        &[],
        &[],
        &hex(&sha256(b"what was signed")),
    );
    let bad = s3
        .send(Method::PUT, &key, &[], headers, b"what was sent!!".to_vec())
        .await;
    assert_eq!(bad.error(), (400, "XAmzContentSHA256Mismatch".into()));
    let sum = md5_base64(b"other");
    let bad = s3
        .call(Method::PUT, &key, &[], &[("content-md5", &sum)], b"body")
        .await;
    assert_eq!(bad.error(), (400, "BadDigest".into()));
    assert_eq!(s3.get(&key).await.ok().body, b"a{}");
}

/// `aws-chunked` bodies as the AWS SDKs (checksum trailer) and minio-go (signed chunks) send them.
async fn chunked(s3: &Client, b: &str) {
    use base64::Engine as _;
    let key = format!("/{b}/chunked");
    let body = bytes(BLOCK + 70_000, 3);
    let length = body.len().to_string();
    let crc = |b: &[u8]| {
        base64::engine::general_purpose::STANDARD.encode(crc32fast::hash(b).to_be_bytes())
    };
    for (sum, status) in [(crc(&body), 200), (crc(b"other"), 400)] {
        let headers = [
            ("content-encoding", "aws-chunked"),
            ("x-amz-decoded-content-length", length.as_str()),
            ("x-amz-trailer", "x-amz-checksum-crc32"),
        ];
        let kind = "STREAMING-UNSIGNED-PAYLOAD-TRAILER";
        let (headers, _, _) = s3.sign(&Method::PUT, &key, &[], &headers, kind);
        let mut raw = Vec::new();
        for chunk in body.chunks(65_536) {
            raw.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
            raw.extend_from_slice(chunk);
            raw.extend_from_slice(b"\r\n");
        }
        raw.extend_from_slice(format!("0\r\nx-amz-checksum-crc32:{sum}\r\n\r\n").as_bytes());
        let put = s3.send(Method::PUT, &key, &[], headers, raw).await;
        assert_eq!(put.status, status, "{}", put.text());
        let got = s3.get(&key).await.ok();
        assert!(got.body == body);
        assert_eq!(got.header("content-encoding"), "");
    }
    for tampered in [false, true] {
        let headers = [
            ("content-encoding", "aws-chunked"),
            ("x-amz-decoded-content-length", length.as_str()),
        ];
        let kind = "STREAMING-AWS4-HMAC-SHA256-PAYLOAD";
        let (headers, date, mut previous) = s3.sign(&Method::PUT, &key, &[], &headers, kind);
        let signer = signing_key(&s3.secret, &date[..8], "us-east-1");
        let mut raw = Vec::new();
        for chunk in body.chunks(65_536).chain([&[][..]]) {
            let text = format!(
                "AWS4-HMAC-SHA256-PAYLOAD\n{date}\n{}/us-east-1/s3/aws4_request\n{previous}\n{}\n{}",
                &date[..8],
                hex(&sha256(b"")),
                hex(&sha256(chunk))
            );
            previous = hmac(&signer, &text);
            raw.extend_from_slice(
                format!("{:x};chunk-signature={previous}\r\n", chunk.len()).as_bytes(),
            );
            raw.extend_from_slice(chunk);
            raw.extend_from_slice(b"\r\n");
        }
        if tampered {
            let at = raw.len() / 2;
            raw[at] ^= 1;
        }
        let put = s3.send(Method::PUT, &key, &[], headers, raw).await;
        assert_eq!(
            put.status,
            if tampered { 403 } else { 200 },
            "{}",
            put.text()
        );
        assert!(s3.get(&key).await.ok().body == body);
    }
}

async fn buckets(s3: &Client, b: &str) {
    assert!(s3.get("/").await.ok().all("Name").contains(&b.to_owned()));
    let path = format!("/{b}");
    assert_eq!(
        s3.put(&path, b"").await.error(),
        (409, "BucketAlreadyOwnedByYou".into())
    );
    s3.call(Method::HEAD, &path, &[], &[], b"").await.ok();
    s3.call(Method::GET, &path, &[("location", "")], &[], b"")
        .await
        .ok();
    assert_eq!(
        s3.put("/Not_A_Bucket", b"").await.error(),
        (400, "InvalidBucketName".into())
    );
    s3.put(&format!("{path}/k"), b"x").await.ok();
    let full = s3.call(Method::DELETE, &path, &[], &[], b"").await;
    assert_eq!(full.error(), (409, "BucketNotEmpty".into()));
    s3.call(Method::DELETE, &format!("{path}/k"), &[], &[], b"")
        .await
        .ok();
    assert_eq!(
        s3.call(Method::DELETE, &path, &[], &[], b"").await.status,
        204
    );
    assert_eq!(
        s3.call(Method::HEAD, &path, &[], &[], b"").await.status,
        404
    );
    assert_eq!(
        s3.call(Method::DELETE, &path, &[], &[], b"").await.error(),
        (404, "NoSuchBucket".into())
    );
}

/// Everything a client may count on, on any S3 server.
async fn cases(s3: &Client) {
    let run = blok_objects::now_ms();
    let bucket = |name: &str| format!("parity-{name}-{run}");
    for name in [
        "objects",
        "ranges",
        "listing",
        "multipart",
        "signatures",
        "chunked",
        "buckets",
    ] {
        s3.put(&format!("/{}", bucket(name)), b"").await.ok();
    }
    objects(s3, &bucket("objects")).await;
    ranges_and_conditions(s3, &bucket("ranges")).await;
    listing(s3, &bucket("listing")).await;
    multipart(s3, &bucket("multipart")).await;
    signatures(s3, &bucket("signatures")).await;
    chunked(s3, &bucket("chunked")).await;
    buckets(s3, &bucket("buckets")).await;
}

/// A store in this process.
struct Store {
    service: Arc<Service>,
    client: Client,
}

impl Store {
    async fn start(url: &str, members: Vec<Member>) -> Self {
        let index: Arc<dyn ObjectIndex> = Arc::new(SqlObjects::connect(url, 8).await.unwrap());
        let cluster = Arc::new(Cluster::new(members, 3).unwrap());
        cluster.refresh().await;
        let service = Service::new(
            index,
            cluster,
            RootKey::new(ROOT).unwrap(),
            Options::default(),
        );
        let client = Self::key(&service, "", None, false).await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let router = s3::router(Arc::clone(&service));
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let client = Client { endpoint, ..client };
        Self { service, client }
    }

    async fn on(dir: &Path) -> Self {
        std::fs::create_dir_all(dir).unwrap();
        let url = format!("sqlite://{}?mode=rwc", dir.join("index.sqlite").display());
        Self::start(&url, vec![local(dir, "a")]).await
    }

    async fn key(
        service: &Service,
        endpoint: &str,
        buckets: Option<Vec<String>>,
        read_only: bool,
    ) -> Client {
        let access_key = blok_objects::keys::new_access_key().unwrap();
        let credential = Credential {
            access_key: access_key.clone(),
            label: String::new(),
            buckets,
            read_only,
            created_ms: 0,
        };
        service.index.add_credential(&credential).await.unwrap();
        let secret = RootKey::new(ROOT).unwrap().secret(&access_key);
        Client::new(endpoint, &access_key, &secret)
    }

    fn jobs(&self) -> Maintenance {
        Maintenance {
            index: Arc::clone(&self.service.index),
            cluster: Arc::clone(&self.service.cluster),
        }
    }
}

fn local(dir: &Path, name: &str) -> Member {
    Member {
        name: name.into(),
        zone: name.into(),
        replica: Arc::new(LocalStore::open(&dir.join(name)).unwrap()),
    }
}

/// Every blob's file under a replica's folder.
fn files(dir: &Path) -> Vec<std::path::PathBuf> {
    let shards = std::fs::read_dir(dir.join("blobs")).unwrap();
    shards
        .flat_map(|s| std::fs::read_dir(s.unwrap().path()).unwrap())
        .map(|f| f.unwrap().path())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_subset_on_sqlite() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::on(dir.path()).await;
    cases(&store.client).await;
    assert_eq!(
        std::fs::read_dir(dir.path().join("a/tmp")).unwrap().count(),
        0
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_subset_on_postgres_with_three_replicas() {
    let Ok(url) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        eprintln!("skip: BLOK_TEST_POSTGRES_URL is not set");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let members = ["a", "b", "c"].map(|n| local(dir.path(), n)).to_vec();
    cases(&Store::start(&url, members).await.client).await;
}

/// `scripts/s3-parity.sh`: the same cases against the server BLOK's stands in for.
#[tokio::test(flavor = "multi_thread")]
async fn the_subset_on_another_server() {
    let Ok(endpoint) = std::env::var("BLOK_S3_PARITY_ENDPOINT") else {
        eprintln!("skip: BLOK_S3_PARITY_ENDPOINT is not set");
        return;
    };
    let var = |name: &str| std::env::var(format!("BLOK_S3_PARITY_{name}")).unwrap();
    cases(&Client::new(
        &endpoint,
        &var("ACCESS_KEY"),
        &var("SECRET_KEY"),
    ))
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_corrupt_disk_is_never_served() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::on(dir.path()).await;
    let s3 = &store.client;
    s3.put("/data", b"").await.ok();
    let body = bytes(3 * BLOCK, 1);
    s3.put("/data/big", &body).await.ok();
    s3.put("/data/small", b"a few bytes").await.ok();
    for path in files(&dir.path().join("a")) {
        let mut raw = std::fs::read(&path).unwrap();
        let at = if raw.len() > BLOCK { 2 * BLOCK + 7 } else { 3 };
        raw[at] ^= 0x10;
        std::fs::write(&path, raw).unwrap();
    }
    assert_eq!(
        s3.get("/data/small").await.error(),
        (500, "InternalError".into())
    );
    // The blocks before the bad one are whole; the answer breaks off instead of lying.
    let range = format!("bytes=0-{}", 2 * BLOCK - 1);
    let whole = s3
        .call(Method::GET, "/data/big", &[], &[("range", &range)], b"")
        .await
        .ok();
    assert!(whole.body == body[..2 * BLOCK]);
    let cut = s3.get("/data/big").await;
    assert!(cut.body.len() < body.len());
    // Nothing to repair from: reported, and not deleted.
    let report = store.jobs().scrub(true).await.unwrap();
    assert_eq!((report.checked, report.broken, report.repaired), (2, 2, 0));
    // Written again, it is whole again.
    s3.put("/data/small", b"a few bytes").await.ok();
    assert_eq!(s3.get("/data/small").await.ok().body, b"a few bytes");
}

#[tokio::test(flavor = "multi_thread")]
async fn replicas_break_and_come_back() {
    let dir = tempfile::tempdir().unwrap();
    // Two folders here and one replica over HTTP.
    let far = LocalStore::open(&dir.path().join("far")).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let token = "a-token-of-at-least-32-characters-here";
    let router = replica_api::router(far, token);
    let serving = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let remote = Member {
        name: "far".into(),
        zone: "far".into(),
        replica: Arc::new(RemoteReplica::new(&format!("http://{addr}"), token).unwrap()),
    };
    let url = format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("i.sqlite").display()
    );
    let members = vec![local(dir.path(), "a"), local(dir.path(), "b"), remote];
    let store = Store::start(&url, members).await;
    let s3 = &store.client;
    s3.put("/data", b"").await.ok();
    let body = bytes(2 * BLOCK + 9, 2);
    s3.put("/data/k", &body).await.ok();
    let everywhere = |n: usize| {
        let root = dir.path().to_owned();
        async move {
            for _ in 0..200 {
                if ["a", "b", "far"]
                    .iter()
                    .all(|d| files(&root.join(d)).len() == n)
                {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            panic!("not {n} blobs on every replica");
        }
    };
    everywhere(1).await;

    // One copy corrupt and one gone: served from the third, then both are made again.
    let copy = files(&dir.path().join("a")).remove(0);
    let good = std::fs::read(&copy).unwrap();
    let mut bad = good.clone();
    bad[BLOCK + 1] ^= 1;
    std::fs::write(&copy, bad).unwrap();
    std::fs::remove_file(files(&dir.path().join("b")).remove(0)).unwrap();
    assert!(s3.get("/data/k").await.ok().body == body);
    for _ in 0..100 {
        store.jobs().repair_due().await.unwrap();
        if std::fs::read(&copy).unwrap() == good {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    everywhere(1).await;
    assert!(std::fs::read(&copy).unwrap() == good);
    let report = store.jobs().scrub(true).await.unwrap();
    assert_eq!((report.checked, report.broken), (1, 0));

    // The other host dies: writes still have their quorum, and wait for it to come back.
    serving.abort();
    tokio::time::sleep(Duration::from_millis(50)).await;
    s3.put("/data/while-down", b"still written").await.ok();
    assert_eq!(s3.get("/data/while-down").await.ok().body, b"still written");
    assert!(s3.get("/data/k").await.ok().body == body);

    // Without a quorum nothing is acknowledged.
    let lonely = tempfile::tempdir().unwrap();
    let dead = |name: &str| Member {
        name: name.into(),
        zone: name.into(),
        replica: Arc::new(RemoteReplica::new("http://127.0.0.1:1", token).unwrap()),
    };
    let store = Store::start(
        "sqlite::memory:",
        vec![local(lonely.path(), "a"), dead("x"), dead("y")],
    )
    .await;
    store.client.put("/data", b"").await.ok();
    let refused = store.client.put("/data/k", b"x").await;
    assert_eq!(refused.error(), (503, "ServiceUnavailable".into()));
    assert_eq!(store.client.get("/data/k").await.status, 404);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replica_taken_out_of_the_store_is_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("i.sqlite").display()
    );
    let index: Arc<dyn ObjectIndex> = Arc::new(SqlObjects::connect(&url, 1).await.unwrap());
    let all = ["a", "b", "c", "d"].map(|n| local(dir.path(), n)).to_vec();
    let store = Store::start(&url, all.clone()).await;
    store.client.put("/data", b"").await.ok();
    for n in 0..8_u64 {
        store
            .client
            .put(&format!("/data/{n}"), &bytes(5000, n))
            .await
            .ok();
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    let cluster = Arc::new(Cluster::new(all[1..].to_vec(), 3).unwrap());
    cluster.refresh().await;
    let jobs = Maintenance {
        index: Arc::clone(&index),
        cluster,
    };
    let report = jobs.scrub(false).await.unwrap();
    assert!(
        report.broken > 0 && report.broken == report.repaired,
        "{report:?}"
    );
    for name in ["b", "c", "d"] {
        assert_eq!(files(&dir.path().join(name)).len(), 8);
    }
    for blob in index.blobs("", 100).await.unwrap() {
        let mut placement = blob.placement;
        placement.sort();
        assert_eq!(placement, ["b", "c", "d"]);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn access_keys_reach_what_they_were_given() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::on(dir.path()).await;
    let s3 = &store.client;
    for bucket in ["mine", "other"] {
        s3.put(&format!("/{bucket}"), b"").await.ok();
        s3.put(&format!("/{bucket}/k"), bucket.as_bytes())
            .await
            .ok();
    }
    let scoped = Store::key(
        &store.service,
        &s3.endpoint,
        Some(vec!["mine".into()]),
        false,
    )
    .await;
    let denied = (403, "AccessDenied".to_owned());
    scoped.put("/mine/new", b"x").await.ok();
    assert_eq!(scoped.get("/").await.ok().all("Name"), ["mine"]);
    assert_eq!(scoped.get("/other/k").await.error(), denied);
    assert_eq!(scoped.put("/other/k", b"x").await.error(), denied);
    assert_eq!(scoped.put("/another", b"").await.error(), denied);
    assert_eq!(
        scoped
            .call(Method::DELETE, "/mine", &[], &[], b"")
            .await
            .error(),
        denied
    );
    let source = [("x-amz-copy-source", "/other/k")];
    assert_eq!(
        scoped
            .call(Method::PUT, "/mine/stolen", &[], &source, b"")
            .await
            .error(),
        denied
    );

    let reader = Store::key(&store.service, &s3.endpoint, None, true).await;
    reader.get("/other/k").await.ok();
    assert_eq!(reader.put("/mine/k", b"x").await.error(), denied);
    assert_eq!(
        reader
            .call(Method::POST, "/mine", &[("delete", "")], &[], b"<Delete/>")
            .await
            .error(),
        denied
    );
    // What is not in the subset says so.
    let refused = s3
        .call(
            Method::PUT,
            "/mine/k",
            &[],
            &[("x-amz-server-side-encryption", "AES256")],
            b"x",
        )
        .await;
    assert_eq!(refused.error(), (501, "NotImplemented".into()));
    // A browser asks first.
    let asks = s3
        .http
        .request(Method::OPTIONS, format!("{}/mine/k", s3.endpoint));
    let allowed = asks
        .header("access-control-request-headers", "content-type")
        .send()
        .await
        .unwrap();
    assert_eq!(allowed.status(), 204);
    assert_eq!(allowed.headers()["access-control-allow-origin"], "*");
    assert_eq!(
        allowed.headers()["access-control-allow-headers"],
        "content-type"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn only_unused_blobs_are_collected() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::on(dir.path()).await;
    let s3 = &store.client;
    let blobs = || files(&dir.path().join("a")).len();
    s3.put("/data", b"").await.ok();
    s3.put("/data/a", b"same").await.ok();
    s3.put("/data/b", b"same").await.ok();
    assert_eq!(blobs(), 1, "the same bytes are kept once");
    s3.put("/data/c", b"goes").await.ok();
    s3.call(Method::DELETE, "/data/c", &[], &[], b"").await.ok();
    s3.call(Method::DELETE, "/data/a", &[], &[], b"").await.ok();
    let id = start(s3, "/data/open", &[]).await;
    let query = [("partNumber", "1"), ("uploadId", id.as_str())];
    s3.call(Method::PUT, "/data/open", &query, &[], b"part")
        .await
        .ok();
    // Written, and never committed.
    let stray = write_stray(&store, b"stray").await;
    assert_eq!(blobs(), 4);

    let jobs = store.jobs();
    assert_eq!(
        jobs.collect(&Schedule::default()).await.unwrap(),
        0,
        "all of it is new"
    );
    tokio::time::sleep(Duration::from_millis(30)).await;
    let mut now = Schedule {
        unused_after: Duration::from_millis(10),
        ..Schedule::default()
    };
    assert_eq!(jobs.collect(&now).await.unwrap(), 2, "`goes` and {stray}");
    assert_eq!(s3.get("/data/b").await.ok().body, b"same");
    now.upload_expires = Duration::from_millis(10);
    assert_eq!(jobs.collect(&now).await.unwrap(), 1);
    assert_eq!(blobs(), 1);
}

/// Writes a blob past the index, as a crash before the commit does.
async fn write_stray(store: &Store, content: &'static [u8]) -> String {
    let mut writer = store.service.cluster.write();
    writer
        .write(blok_objects::blob::Block::new(content.into()))
        .await
        .unwrap();
    writer.finish().await.unwrap().blob
}

#[tokio::test(flavor = "multi_thread")]
async fn a_backup_is_restored_somewhere_else() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::on(&dir.path().join("one")).await;
    let s3 = &store.client;
    s3.put("/data", b"").await.ok();
    let body = bytes(BLOCK + 5, 8);
    s3.call(Method::PUT, "/data/k", &[], &[("x-amz-meta-a", "1")], &body)
        .await
        .ok();
    s3.put("/data/empty", b"").await.ok();
    multipart(s3, "data").await;
    let out = dir.path().join("backup");
    let (index, cluster) = (&store.service.index, &store.service.cluster);
    let first = backup::backup(index, cluster, &out).await.unwrap();
    assert_eq!((first.buckets, first.objects), (1, 4));
    let again = backup::backup(index, cluster, &out).await.unwrap();
    assert_eq!(
        (again.objects, again.blobs),
        (4, 0),
        "only what is new is copied"
    );

    let two = Store::on(&dir.path().join("two")).await;
    let (index, cluster) = (&two.service.index, &two.service.cluster);
    let restored = backup::restore(index, cluster, &out).await.unwrap();
    assert_eq!((restored.buckets, restored.objects), (1, 4));
    // The access keys came along.
    let moved = Client {
        endpoint: two.client.endpoint.clone(),
        ..s3.clone()
    };
    let got = moved.get("/data/k").await.ok();
    assert!(got.body == body);
    assert_eq!(got.header("x-amz-meta-a"), "1");
    assert_eq!(moved.get("/data/empty").await.ok().body, b"");
    assert!(
        backup::restore(index, cluster, &out).await.is_err(),
        "only to an empty store"
    );

    // A cut index is refused.
    let raw = std::fs::read_to_string(out.join("index.ndjson")).unwrap();
    let cut = raw.lines().take(3).collect::<Vec<_>>().join("\n");
    std::fs::write(out.join("index.ndjson"), cut).unwrap();
    let three = Store::on(&dir.path().join("three")).await;
    let refused = backup::restore(&three.service.index, &three.service.cluster, &out).await;
    assert!(refused.unwrap_err().to_string().contains("cut"));
}
