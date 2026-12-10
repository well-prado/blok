//! Studio Metadata API (`/__blok/{saved-filters,webhooks,dashboards}` & `/__blok/api/metadata/*`).

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get};
use axum::{Json, Router};
use blok_engine::MetadataRecord;
use serde_json::{Value, json};

use crate::studio_api::StudioState;

pub fn router() -> Router<StudioState> {
    Router::new()
        .route("/__blok/api/metadata/:namespace", get(list_namespace))
        .route(
            "/__blok/api/metadata/:namespace/:key",
            get(get_entry).put(put_entry).delete(delete_entry),
        )
        .route(
            "/__blok/saved-filters",
            get(list_saved_filters).post(upsert_saved_filter),
        )
        .route("/__blok/saved-filters/:key", delete(delete_saved_filter))
        .route("/__blok/webhooks", get(list_webhooks).post(upsert_webhook))
        .route("/__blok/webhooks/:key", delete(delete_webhook))
        .route(
            "/__blok/dashboards",
            get(list_dashboards).post(upsert_dashboard),
        )
        .route("/__blok/dashboards/:key", delete(delete_dashboard))
}

async fn list_saved_filters(state: State<StudioState>) -> (StatusCode, Json<Value>) {
    list_namespace(state, Path("saved-filters".to_owned())).await
}
async fn upsert_saved_filter(
    state: State<StudioState>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let key = extract_record_key(&body, "filter");
    put_entry(state, Path(("saved-filters".to_owned(), key)), Json(body)).await
}
async fn delete_saved_filter(
    state: State<StudioState>,
    Path(key): Path<String>,
) -> (StatusCode, Json<Value>) {
    delete_entry(state, Path(("saved-filters".to_owned(), key))).await
}

async fn list_webhooks(state: State<StudioState>) -> (StatusCode, Json<Value>) {
    list_namespace(state, Path("webhooks".to_owned())).await
}
async fn upsert_webhook(
    state: State<StudioState>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let key = extract_record_key(&body, "webhook");
    put_entry(state, Path(("webhooks".to_owned(), key)), Json(body)).await
}
async fn delete_webhook(
    state: State<StudioState>,
    Path(key): Path<String>,
) -> (StatusCode, Json<Value>) {
    delete_entry(state, Path(("webhooks".to_owned(), key))).await
}

async fn list_dashboards(state: State<StudioState>) -> (StatusCode, Json<Value>) {
    list_namespace(state, Path("dashboards".to_owned())).await
}
async fn upsert_dashboard(
    state: State<StudioState>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let key = extract_record_key(&body, "dashboard");
    put_entry(state, Path(("dashboards".to_owned(), key)), Json(body)).await
}
async fn delete_dashboard(
    state: State<StudioState>,
    Path(key): Path<String>,
) -> (StatusCode, Json<Value>) {
    delete_entry(state, Path(("dashboards".to_owned(), key))).await
}

fn extract_record_key(body: &Value, fallback: &str) -> String {
    body.get("id")
        .or_else(|| body.get("name"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map_or_else(|| fallback.to_owned(), ToOwned::to_owned)
}

async fn list_namespace(
    State(state): State<StudioState>,
    Path(namespace): Path<String>,
) -> (StatusCode, Json<Value>) {
    let Some(store) = &state.metadata_store else {
        return (
            StatusCode::NOT_IMPLEMENTED,
            Json(json!({ "error": "metadata_store_not_configured" })),
        );
    };
    match store.list(&namespace).await {
        Ok(items) => (StatusCode::OK, Json(json!({ "items": items }))),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.code, "message": err.message })),
        ),
    }
}

async fn get_entry(
    State(state): State<StudioState>,
    Path((namespace, key)): Path<(String, String)>,
) -> (StatusCode, Json<Value>) {
    let Some(store) = &state.metadata_store else {
        return (
            StatusCode::NOT_IMPLEMENTED,
            Json(json!({ "error": "metadata_store_not_configured" })),
        );
    };
    match store.get(&namespace, &key).await {
        Ok(Some(item)) => (StatusCode::OK, Json(json!({ "item": item }))),
        Ok(None) => (StatusCode::NOT_FOUND, Json(json!({ "error": "not_found" }))),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.code, "message": err.message })),
        ),
    }
}

async fn put_entry(
    State(state): State<StudioState>,
    Path((namespace, key)): Path<(String, String)>,
    Json(value): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let Some(store) = &state.metadata_store else {
        return (
            StatusCode::NOT_IMPLEMENTED,
            Json(json!({ "error": "metadata_store_not_configured" })),
        );
    };
    let rec = MetadataRecord {
        namespace,
        key,
        value,
        updated_at_ms: state.clock.now_ms(),
    };
    match store.put(&rec).await {
        Ok(()) => (StatusCode::OK, Json(json!({ "item": rec }))),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.code, "message": err.message })),
        ),
    }
}

async fn delete_entry(
    State(state): State<StudioState>,
    Path((namespace, key)): Path<(String, String)>,
) -> (StatusCode, Json<Value>) {
    let Some(store) = &state.metadata_store else {
        return (
            StatusCode::NOT_IMPLEMENTED,
            Json(json!({ "error": "metadata_store_not_configured" })),
        );
    };
    match store.delete(&namespace, &key).await {
        Ok(deleted) => (StatusCode::OK, Json(json!({ "deleted": deleted }))),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.code, "message": err.message })),
        ),
    }
}
