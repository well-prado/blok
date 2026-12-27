//! The app's dashboards for Studio (CLOUD-12): `dashboards/<name>.json`, read-only.
//!
//! `GET /__blok/api/dashboards` lists them (`{ "dashboards": [{ name, title, panels, file,
//! error? }] }`), `GET /__blok/api/dashboards/:name` answers one file's JSON. A name is the file
//! stem, letters, digits, `-` and `_` only; anything else is 400, a missing file 404 and a file
//! that is not a JSON object 422 `invalid_dashboard`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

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

/// Where the app's dashboards are read from.
#[derive(Debug, Clone)]
pub enum Dashboards {
    /// The project's `dashboards/` folder.
    Folder(PathBuf),
    /// The text of each one by name, as a release kept it.
    Kept(Arc<BTreeMap<String, String>>),
}

impl Dashboards {
    fn names(&self) -> Vec<String> {
        let dir = match self {
            Self::Kept(texts) => return texts.keys().cloned().collect(),
            Self::Folder(dir) => dir,
        };
        let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
        let mut names: Vec<String> = entries
            .filter_map(|entry| {
                let file = entry.file_name().to_string_lossy().into_owned();
                Some(file.strip_suffix(".json")?.to_owned())
            })
            .collect();
        names.sort();
        names
    }

    fn text(&self, name: &str) -> std::io::Result<String> {
        match self {
            Self::Folder(dir) => std::fs::read_to_string(dir.join(format!("{name}.json"))),
            Self::Kept(texts) => {
                let missing = || std::io::Error::from(std::io::ErrorKind::NotFound);
                texts.get(name).cloned().ok_or_else(missing)
            }
        }
    }

    fn read(&self, name: &str) -> Result<Value, (StatusCode, Value)> {
        let text = self.text(name).map_err(|e| {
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
}

fn invalid(name: &str, why: &str) -> (StatusCode, Value) {
    let message = format!("dashboards/{name}.json: {why}");
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        json!({ "error": "invalid_dashboard", "message": message }),
    )
}

async fn list_dashboards(State(state): State<StudioState>) -> (StatusCode, Json<Value>) {
    let Some(all) = state.dashboards.clone() else {
        return (StatusCode::OK, Json(json!({ "dashboards": [] })));
    };
    let listed = tokio::task::spawn_blocking(move || summaries(&all))
        .await
        .unwrap_or_default();
    (StatusCode::OK, Json(json!({ "dashboards": listed })))
}

/// Each dashboard, by name, with its title and panel count (or its error).
fn summaries(all: &Dashboards) -> Vec<Value> {
    let names = all.names().into_iter().filter(|name| valid_name(name));
    names
        .map(|name| {
            let file = format!("dashboards/{name}.json");
            match all.read(&name) {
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
    let Some(all) = state.dashboards.clone() else {
        let body =
            json!({ "error": "not_found", "message": "This server has no dashboards folder." });
        return (StatusCode::NOT_FOUND, Json(body));
    };
    let read = tokio::task::spawn_blocking(move || all.read(&name)).await;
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
