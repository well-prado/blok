//! `blokctl objects replica`: a [`LocalStore`] for the stores of other hosts, behind a token.
//! It is not S3 and not for clients: it belongs on a private network.

use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderName, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use futures::StreamExt as _;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq as _;

use crate::StoreError;
use crate::blob::{BLOCK, Block, Manifest, valid_id};
use crate::body::Blocks;
use crate::local::LocalStore;
use crate::replica::{Health, Replica as _};

/// How many bytes of an `open` answer are the manifest.
pub const MANIFEST_LEN: HeaderName = HeaderName::from_static("x-blok-manifest-len");

/// The name the replica gave the blob it wrote.
#[derive(Debug, Serialize, Deserialize)]
pub struct WrittenAnswer {
    pub blob: String,
}

impl IntoResponse for StoreError {
    fn into_response(self) -> Response {
        let status = match self {
            Self::Missing => StatusCode::NOT_FOUND,
            Self::Corrupt(_) => StatusCode::UNPROCESSABLE_ENTITY,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        (status, self.to_string()).into_response()
    }
}

/// The replica API over `store`, for callers that send `token`.
pub fn router(store: LocalStore, token: &str) -> Router {
    let token: Arc<str> = token.into();
    Router::new()
        .route("/v1/space", get(space))
        .route("/v1/blobs", get(list).post(write))
        .route("/v1/blobs/:blob", get(read).delete(remove))
        .route("/v1/blobs/:blob/health", get(health))
        .layer(axum::middleware::from_fn_with_state(token, authorize))
        .with_state(store)
}

async fn authorize(State(token): State<Arc<str>>, request: Request, next: Next) -> Response {
    let sent = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.as_bytes().strip_prefix(b"Bearer "))
        .unwrap_or_default();
    if bool::from(sent.ct_eq(token.as_bytes())) {
        next.run(request).await
    } else {
        StatusCode::UNAUTHORIZED.into_response()
    }
}

async fn space(State(store): State<LocalStore>) -> Result<Response, StoreError> {
    Ok(Json(store.space().await?).into_response())
}

#[derive(Debug, Deserialize)]
struct ListQuery {
    #[serde(default)]
    after: String,
    limit: usize,
}

async fn list(
    State(store): State<LocalStore>,
    Query(q): Query<ListQuery>,
) -> Result<Response, StoreError> {
    if !q.after.is_empty() && !valid_id(&q.after) {
        return Err(StoreError::Missing);
    }
    Ok(Json(store.list(&q.after, q.limit.min(10_000)).await?).into_response())
}

/// Writes the body as a blob. A body that breaks off leaves nothing.
async fn write(State(store): State<LocalStore>, body: Body) -> Result<Response, StoreError> {
    let mut stream = body.into_data_stream();
    let mut blocks = Blocks::new(None);
    let mut sink = store.begin().await?;
    let mut manifest = Manifest::default();
    loop {
        let block = match blocks.pop() {
            Some(bytes) => bytes,
            None => match stream.next().await {
                Some(Ok(bytes)) => {
                    blocks.push(bytes);
                    continue;
                }
                Some(Err(e)) => return Err(StoreError::Replica(format!("the body broke: {e}"))),
                None => match blocks.last() {
                    Some(bytes) => bytes,
                    None => break,
                },
            },
        };
        let block = tokio::task::spawn_blocking(move || Block::new(block)).await?;
        manifest.push(&block);
        sink.write(block).await?;
    }
    if manifest.len == 0 {
        return Err(StoreError::Replica("an empty blob".to_owned()));
    }
    let blob = manifest.id();
    sink.finish(&manifest, &blob).await?;
    Ok((StatusCode::CREATED, Json(WrittenAnswer { blob })).into_response())
}

#[derive(Debug, Deserialize)]
struct ReadQuery {
    open: Option<usize>,
    #[serde(default)]
    at: u64,
    #[serde(default)]
    len: usize,
}

async fn read(
    State(store): State<LocalStore>,
    Path(blob): Path<String>,
    Query(q): Query<ReadQuery>,
) -> Result<Response, StoreError> {
    if let Some(index) = q.open {
        let (manifest, bytes) = store.open(&blob, index).await?;
        let head = manifest.encode();
        let headers = [(MANIFEST_LEN, head.len().to_string())];
        let parts = [Bytes::from(head), bytes].map(Ok::<_, std::io::Error>);
        return Ok((headers, Body::from_stream(futures::stream::iter(parts))).into_response());
    }
    // The caller checks these bytes against the digest it already has.
    Ok(store
        .raw(&blob, q.at, q.len.min(BLOCK))
        .await?
        .into_response())
}

#[derive(Debug, Deserialize)]
struct HealthQuery {
    #[serde(default)]
    deep: bool,
}

async fn health(
    State(store): State<LocalStore>,
    Path(blob): Path<String>,
    Query(q): Query<HealthQuery>,
) -> Result<Json<Health>, StoreError> {
    Ok(Json(store.check(&blob, q.deep).await?))
}

#[derive(Debug, Deserialize)]
struct RemoveQuery {
    before: i64,
}

async fn remove(
    State(store): State<LocalStore>,
    Path(blob): Path<String>,
    Query(q): Query<RemoveQuery>,
) -> Result<Json<bool>, StoreError> {
    Ok(Json(store.remove(&blob, q.before).await?))
}
