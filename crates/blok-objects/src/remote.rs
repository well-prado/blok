//! A replica on another host, reached by HTTP (`replica_api` is the other side). On BLOK Cloud's
//! own hosts the way there is the `WireGuard` mesh.

use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures::SinkExt as _;
use futures::channel::mpsc;
use reqwest::{Client, Method, RequestBuilder, Response, StatusCode};
use tokio::task::JoinHandle;

use crate::StoreError;
use crate::blob::{Block, Manifest};
use crate::replica::{Found, Health, Replica, Sink, Space};
use crate::replica_api::{MANIFEST_LEN, WrittenAnswer};

/// Reading every block of a large blob takes a while.
const DEEP_TIMEOUT: Duration = Duration::from_mins(30);
const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// Another host's `blokctl objects replica`.
#[derive(Clone)]
pub struct RemoteReplica {
    http: Client,
    url: String,
    token: String,
}

impl std::fmt::Debug for RemoteReplica {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteReplica")
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

fn net(e: reqwest::Error) -> StoreError {
    // Without the URL: it says nothing the replica's name does not.
    StoreError::Replica(e.without_url().to_string())
}

impl RemoteReplica {
    pub fn new(url: &str, token: &str) -> Result<Self, StoreError> {
        let http = Client::builder()
            .connect_timeout(Duration::from_secs(3))
            .read_timeout(DEEP_TIMEOUT)
            .no_proxy()
            .build()
            .map_err(net)?;
        Ok(Self {
            http,
            url: url.trim_end_matches('/').to_owned(),
            token: token.to_owned(),
        })
    }

    fn call(&self, method: Method, path: &str) -> RequestBuilder {
        self.http
            .request(method, format!("{}/v1/{path}", self.url))
            .bearer_auth(&self.token)
    }

    async fn send(&self, request: RequestBuilder) -> Result<Response, StoreError> {
        let answer = request.send().await.map_err(net)?;
        match answer.status() {
            s if s.is_success() => Ok(answer),
            StatusCode::NOT_FOUND => Err(StoreError::Missing),
            StatusCode::UNPROCESSABLE_ENTITY => {
                Err(StoreError::Corrupt(answer.text().await.unwrap_or_default()))
            }
            s => Err(StoreError::Replica(format!("HTTP {s}"))),
        }
    }

    async fn get<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T, StoreError> {
        let request = self.call(Method::GET, path).timeout(CALL_TIMEOUT);
        self.send(request).await?.json().await.map_err(net)
    }
}

#[async_trait]
impl Replica for RemoteReplica {
    async fn begin(&self) -> Result<Box<dyn Sink>, StoreError> {
        let (body, blocks) = mpsc::channel::<Result<Bytes, std::io::Error>>(1);
        let (this, request) = (
            self.clone(),
            self.call(Method::POST, "blobs")
                .body(reqwest::Body::wrap_stream(blocks)),
        );
        let answer = tokio::spawn(async move {
            let answer = this.send(request).await?;
            Ok(answer.json::<WrittenAnswer>().await.map_err(net)?.blob)
        });
        Ok(Box::new(RemoteSink {
            body: Some(body),
            answer,
        }))
    }

    async fn open(&self, blob: &str, index: usize) -> Result<(Manifest, Bytes), StoreError> {
        let request = self
            .call(Method::GET, &format!("blobs/{blob}?open={index}"))
            .timeout(CALL_TIMEOUT);
        let answer = self.send(request).await?;
        let split = answer
            .headers()
            .get(MANIFEST_LEN)
            .and_then(|v| v.to_str().ok()?.parse::<usize>().ok());
        let raw = answer.bytes().await.map_err(net)?;
        let Some(split) = split.filter(|n| *n <= raw.len()) else {
            return Err(StoreError::Replica("not an answer of a replica".to_owned()));
        };
        let manifest = Manifest::decode(&raw[..split], blob)?;
        let bytes = manifest.check(index, raw.slice(split..), blob)?;
        Ok((manifest, bytes))
    }

    async fn block(
        &self,
        blob: &str,
        manifest: &Manifest,
        index: usize,
    ) -> Result<Bytes, StoreError> {
        let (at, len) = manifest.extent(index);
        let request = self
            .call(Method::GET, &format!("blobs/{blob}?at={at}&len={len}"))
            .timeout(CALL_TIMEOUT);
        let bytes = self.send(request).await?.bytes().await.map_err(net)?;
        manifest.check(index, bytes, blob)
    }

    async fn check(&self, blob: &str, deep: bool) -> Result<Health, StoreError> {
        let request = self
            .call(Method::GET, &format!("blobs/{blob}/health?deep={deep}"))
            .timeout(if deep { DEEP_TIMEOUT } else { CALL_TIMEOUT });
        self.send(request).await?.json().await.map_err(net)
    }

    async fn remove(&self, blob: &str, before_ms: i64) -> Result<bool, StoreError> {
        let request = self
            .call(Method::DELETE, &format!("blobs/{blob}?before={before_ms}"))
            .timeout(CALL_TIMEOUT);
        self.send(request).await?.json().await.map_err(net)
    }

    async fn list(&self, after: &str, limit: usize) -> Result<Vec<Found>, StoreError> {
        self.get(&format!("blobs?after={after}&limit={limit}"))
            .await
    }

    async fn space(&self) -> Result<Space, StoreError> {
        self.get("space").await
    }

    fn is_local(&self) -> bool {
        false
    }
}

struct RemoteSink {
    body: Option<mpsc::Sender<Result<Bytes, std::io::Error>>>,
    answer: JoinHandle<Result<String, StoreError>>,
}

impl Drop for RemoteSink {
    /// A body that just ended would look whole to the other side: break it instead.
    fn drop(&mut self) {
        if self.body.is_some() {
            self.answer.abort();
        }
    }
}

#[async_trait]
impl Sink for RemoteSink {
    async fn write(&mut self, block: Block) -> Result<(), StoreError> {
        match &mut self.body {
            Some(body) => body
                .send(Ok(block.bytes))
                .await
                .map_err(|_| StoreError::Replica("the connection closed".to_owned())),
            None => Err(StoreError::Replica("already finished".to_owned())),
        }
    }

    async fn finish(
        mut self: Box<Self>,
        _manifest: &Manifest,
        blob: &str,
    ) -> Result<(), StoreError> {
        self.body = None;
        // The other side hashed what it wrote on its own.
        let written = (&mut self.answer).await??;
        if written == blob {
            Ok(())
        } else {
            Err(StoreError::Corrupt(format!(
                "{blob}: the replica wrote {written}"
            )))
        }
    }
}
