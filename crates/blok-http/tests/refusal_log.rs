//! CLOUD-245: with `log_refusals`, a request answered with 4xx or 5xx leaves one line that names
//! the route and the reason, and nothing the caller sent.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use blok_domain::Principal;
use blok_engine::{EngineBuilder, Logger};
use blok_http::{AnswerOptions, Authenticator, HttpRequest, answer, http_binding};
use serde_json::{Value, json};

#[derive(Default)]
struct Lines(Mutex<Vec<String>>);

impl Logger for Lines {
    fn info(&self, message: &str) {
        self.0.lock().unwrap().push(format!("info {message}"));
    }
    fn error(&self, message: &str) {
        self.0.lock().unwrap().push(format!("error {message}"));
    }
}

/// Signs in whoever sends the `x-user` header, as that subject.
struct ByHeader;

#[async_trait]
impl Authenticator for ByHeader {
    async fn authenticate(&self, req: &HttpRequest) -> Option<Principal> {
        let subject = req.headers.get("x-user")?.first()?.to_owned();
        serde_json::from_value(json!({ "subject": subject })).ok()
    }
}

/// Answers `POST /invites/:token/accept`, whose workflow fails with `code`, and returns the
/// status and the lines logged.
async fn accept(code: &str, user: Option<&str>, log_refusals: bool) -> (u16, Vec<String>) {
    let id = "invites/accept@1";
    let workflow = serde_json::from_value(json!({
        "name": "Accept", "version": "1.0.0",
        "trigger": { "http": {
            "method": "POST", "path": "/invites/:token/accept",
            "auth": { "mode": "required" }, "errors": { "invite_expired": 410, "mail_down": 503 }
        } },
        "steps": [{ "fail": code, "message": "secret-message" }],
        "result": {}
    }))
    .unwrap();
    let binding = http_binding(id, &workflow, &BTreeMap::new())
        .unwrap()
        .unwrap();
    let (engine, _) = EngineBuilder::new().workflow(id, workflow).build().unwrap();
    let lines = Arc::new(Lines::default());
    let options = AnswerOptions {
        log: Arc::clone(&lines) as Arc<dyn Logger>,
        authenticate: Some(Arc::new(ByHeader)),
        log_refusals,
        ..AnswerOptions::default()
    };
    let mut request = HttpRequest {
        method: "POST".to_owned(),
        body: json!({ "password": "secret-password" }),
        params: json!({ "token": "secret-token" }),
        ..HttpRequest::default()
    };
    if let Some(user) = user {
        let value = serde_json::from_value(Value::from(user)).unwrap();
        request.headers.insert("x-user".to_owned(), value);
    }
    let ans = Box::pin(answer(&binding, &engine, &request, &options)).await;
    let said = lines.0.lock().unwrap().clone();
    (ans.status, said)
}

#[tokio::test]
async fn a_refusal_names_the_route_and_the_reason_and_nothing_the_caller_sent() {
    let (status, lines) = accept("invite_expired", None, true).await;
    assert_eq!(status, 401);
    assert_eq!(
        lines,
        [
            "info refused POST /invites/:token/accept status=401 error=unauthenticated caller=- workflow=invites/accept@1"
        ]
    );
    let (status, lines) = accept("invite_expired", Some("usr_1"), true).await;
    assert_eq!(status, 410);
    assert_eq!(
        lines,
        [
            "info refused POST /invites/:token/accept status=410 error=invite_expired caller=usr_1 workflow=invites/accept@1"
        ]
    );
}

#[tokio::test]
async fn a_server_error_is_an_error_line() {
    let (status, lines) = accept("mail_down", Some("usr_1"), true).await;
    assert_eq!(status, 503);
    assert!(
        lines.iter().any(|l| l
            .starts_with("error refused POST /invites/:token/accept status=503 error=mail_down")),
        "{lines:?}"
    );
}

#[tokio::test]
async fn without_the_logging_module_a_refusal_is_silent() {
    let (status, lines) = accept("invite_expired", Some("usr_1"), false).await;
    assert_eq!((status, lines), (410, Vec::new()));
}
