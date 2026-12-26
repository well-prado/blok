//! A test file's fake HTTP service (`"http"` in a node's or a workflow's `<name>.test.json`).
//!
//! A node that calls an outside service (an identity provider's token endpoint, a PSP) only
//! reaches an output when that service answers. The test file lists the answers, and the bench
//! serves them on a loopback port of its own for the file's cases and property checks:
//!
//! ```json
//! {
//!   "connections": { "oidc": { "issuer": "{{http}}", "tokenEndpoint": "{{http}}/token" } },
//!   "http": [{ "method": "POST", "path": "/token", "body": { "id_token": "t" } }]
//! }
//! ```
//!
//! Every `{{http}}` in the file (connections, setup, inputs, the answers themselves) becomes the
//! service's base URL (`http://127.0.0.1:<port>`). The node makes real HTTP calls, so its own
//! code path is the one tested; a request no entry matches gets 404 `{"error": "not_found"}`.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode, header};
use axum::response::Response;
use blok_domain::{BlokError, ErrorCategory};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::commands::node_test::NodeTestFile;
use crate::commands::workflow_test::WorkflowTestFile;

/// The text every `{{http}}` of a test file stands for: the fake service's base URL.
pub const HTTP_PLACEHOLDER: &str = "{{http}}";

/// One answer of the fake service: a request with this method and path gets this status and body.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FakeResponse {
    /// GET, POST, ...; any method when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    /// The path, without the query string (`/token`).
    pub path: String,
    /// 200 when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// The JSON body.
    #[serde(default)]
    pub body: Value,
}

/// A test file that may list the answers of a fake service.
pub trait ListsAnswers: Serialize + serde::de::DeserializeOwned {
    /// Its `"http"` entries.
    fn answers(&self) -> &[FakeResponse];
    /// Notes the base URL the service got.
    fn served_at(&mut self, base: String);
}

impl ListsAnswers for NodeTestFile {
    fn answers(&self) -> &[FakeResponse] {
        &self.http
    }

    fn served_at(&mut self, base: String) {
        self.fake_base = Some(base);
    }
}

impl ListsAnswers for WorkflowTestFile {
    fn answers(&self) -> &[FakeResponse] {
        &self.http
    }

    fn served_at(&mut self, base: String) {
        self.fake_base = Some(base);
    }
}

/// The running fake service; it stops when dropped.
#[derive(Debug)]
pub struct FakeHttp {
    task: tokio::task::JoinHandle<()>,
}

impl Drop for FakeHttp {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// `file` with its `{{http}}` resolved and the fake service that answers there, or `file`
/// unchanged (and no service) when it lists no `http` answers.
pub async fn with_fake_http<T: ListsAnswers>(file: T) -> Result<(T, Option<FakeHttp>), BlokError> {
    if file.answers().is_empty() {
        return Ok((file, None));
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| fake_error(&format!("could not open a loopback port: {e}")))?;
    let addr = listener
        .local_addr()
        .map_err(|e| fake_error(&format!("could not read the loopback port: {e}")))?;
    let base = format!("http://{addr}");
    let raw = serde_json::to_string(&file).map_err(|e| fake_error(&e.to_string()))?;
    let mut resolved: T = serde_json::from_str(&raw.replace(HTTP_PLACEHOLDER, &base))
        .map_err(|e| fake_error(&e.to_string()))?;
    let answers = Arc::new(resolved.answers().to_vec());
    resolved.served_at(base);
    let app = Router::new().fallback(answer).with_state(answers);
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((resolved, Some(FakeHttp { task })))
}

async fn answer(State(answers): State<Arc<Vec<FakeResponse>>>, request: Request) -> Response {
    let path = request.uri().path().to_owned();
    let found = answers
        .iter()
        .find(|a| a.path == path && method_matches(a.method.as_deref(), request.method()));
    let (status, body) = match found {
        Some(a) => (
            a.status
                .and_then(|s| StatusCode::from_u16(s).ok())
                .unwrap_or(StatusCode::OK),
            a.body.to_string(),
        ),
        None => (
            StatusCode::NOT_FOUND,
            serde_json::json!({ "error": "not_found" }).to_string(),
        ),
    };
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/json"),
    );
    response
}

fn method_matches(want: Option<&str>, got: &Method) -> bool {
    want.is_none_or(|m| m.eq_ignore_ascii_case(got.as_str()))
}

fn fake_error(why: &str) -> BlokError {
    BlokError::new(
        "invalid_node_test",
        format!("The test file's fake http service: {why}"),
        "cli.test",
        ErrorCategory::Internal,
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::with_fake_http;
    use crate::commands::node_test::parse_test_file;

    #[tokio::test]
    async fn the_file_points_at_a_loopback_service_that_answers_its_entries() {
        let file = parse_test_file(
            r#"{
              "connections": { "idp": { "tokenEndpoint": "{{http}}/token" } },
              "http": [
                { "method": "POST", "path": "/token", "body": { "issuer": "{{http}}" } },
                { "path": "/refused", "status": 400, "body": { "error": "invalid_grant" } }
              ]
            }"#,
            "t.test.json",
        )
        .unwrap();
        let (file, service) = with_fake_http(file).await.unwrap();
        assert!(service.is_some());
        let token = file.connections["idp"]["tokenEndpoint"].clone();
        let base = token.trim_end_matches("/token").to_owned();
        assert!(base.starts_with("http://127.0.0.1:"), "{token}");
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let answer = client.post(&token).send().await.unwrap();
        assert_eq!(answer.status().as_u16(), 200);
        let body: serde_json::Value = answer.json().await.unwrap();
        assert_eq!(body["issuer"], base.as_str());
        let wrong_method = client.get(&token).send().await.unwrap();
        assert_eq!(
            wrong_method.status().as_u16(),
            404,
            "the entry is POST only"
        );
        let refused = client.get(format!("{base}/refused")).send().await.unwrap();
        assert_eq!(refused.status().as_u16(), 400);
        let missing = client.get(format!("{base}/nope")).send().await.unwrap();
        assert_eq!(missing.status().as_u16(), 404);
    }

    #[tokio::test]
    async fn a_file_without_answers_starts_no_service() {
        let file = parse_test_file(r#"{ "cases": [] }"#, "t.test.json").unwrap();
        let (_, service) = with_fake_http(file).await.unwrap();
        assert!(service.is_none());
    }
}
