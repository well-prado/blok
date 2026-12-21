//! The app's dashboards for Studio (CLOUD-12): `dashboards/<name>.json`, read-only.
//!
//! `GET /__blok/api/dashboards` lists them (`{ "dashboards": [{ name, title, panels, file,
//! error? }] }`), `GET /__blok/api/dashboards/:name` answers one file's JSON. A name is the file
//! stem, letters, digits, `-` and `_` only; anything else is 400, a missing file 404 and a file
//! that is not a JSON object 422 `invalid_dashboard`.

use std::path::Path;

use axum::extract::{Path as UrlPath, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Value, json};

use crate::studio_api::StudioState;

pub fn router() -> Router<StudioState> {
    Router::new()
        .route("/__blok/api/dashboards", get(list_dashboards))
        .route("/__blok/api/dashboards/:name", get(get_dashboard))
}

/// A dashboard's name as the URL and the file carry it.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn read_dashboard(dir: &Path, name: &str) -> Result<Value, (StatusCode, Value)> {
    let path = dir.join(format!("{name}.json"));
    let text = std::fs::read_to_string(&path).map_err(|e| {
        let status = if e.kind() == std::io::ErrorKind::NotFound {
            StatusCode::NOT_FOUND
        } else {
            StatusCode::INTERNAL_SERVER_ERROR
        };
        let message = format!("dashboards/{name}.json: {e}");
        (status, json!({ "error": "not_found", "message": message }))
    })?;
    match serde_json::from_str::<Value>(&text) {
        Ok(value) if value.is_object() => Ok(value),
        Ok(_) => Err(invalid(name, "a dashboard is a JSON object")),
        Err(e) => Err(invalid(name, &e.to_string())),
    }
}

fn invalid(name: &str, why: &str) -> (StatusCode, Value) {
    let message = format!("dashboards/{name}.json: {why}");
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        json!({ "error": "invalid_dashboard", "message": message }),
    )
}

async fn list_dashboards(State(state): State<StudioState>) -> (StatusCode, Json<Value>) {
    let Some(dir) = state.dashboards_dir.clone() else {
        return (StatusCode::OK, Json(json!({ "dashboards": [] })));
    };
    let listed = tokio::task::spawn_blocking(move || summaries(&dir))
        .await
        .unwrap_or_default();
    (StatusCode::OK, Json(json!({ "dashboards": listed })))
}

/// Each `<name>.json` in the folder, by name, with its title and panel count (or its error).
fn summaries(dir: &Path) -> Vec<Value> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|entry| {
                    let file = entry.file_name().to_string_lossy().into_owned();
                    let stem = file.strip_suffix(".json")?;
                    valid_name(stem).then(|| stem.to_owned())
                })
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
        .into_iter()
        .map(|name| {
            let file = format!("dashboards/{name}.json");
            match read_dashboard(dir, &name) {
                Ok(d) => json!({
                    "name": name,
                    "file": file,
                    "title": d.get("title").and_then(Value::as_str).unwrap_or(&name),
                    "panels": d.get("panels").and_then(Value::as_array).map_or(0, Vec::len),
                }),
                Err((_, body)) => json!({
                    "name": name, "file": file, "title": name, "panels": 0,
                    "error": body.get("message").cloned().unwrap_or(Value::Null),
                }),
            }
        })
        .collect()
}

async fn get_dashboard(
    State(state): State<StudioState>,
    UrlPath(name): UrlPath<String>,
) -> (StatusCode, Json<Value>) {
    let name = name.strip_suffix(".json").unwrap_or(&name).to_owned();
    if !valid_name(&name) {
        let body = json!({ "error": "invalid_name", "message": "A dashboard name has letters, digits, - and _ only." });
        return (StatusCode::BAD_REQUEST, Json(body));
    }
    let Some(dir) = state.dashboards_dir.as_deref() else {
        let body =
            json!({ "error": "not_found", "message": "This server has no dashboards folder." });
        return (StatusCode::NOT_FOUND, Json(body));
    };
    let dir = dir.to_path_buf();
    let read = tokio::task::spawn_blocking(move || read_dashboard(&dir, &name)).await;
    match read {
        Ok(Ok(d)) => (StatusCode::OK, Json(d)),
        Ok(Err((status, body))) => (status, Json(body)),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "read_failed", "message": "Reading the dashboard failed." })),
        ),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::valid_name;

    #[test]
    fn a_name_never_leaves_the_folder() {
        assert!(valid_name("blok-overview"));
        assert!(valid_name("Host_1"));
        for bad in ["", "../x", "a/b", "a.b", "a b", "..", "%2e%2e"] {
            assert!(!valid_name(bad), "{bad}");
        }
    }
}
