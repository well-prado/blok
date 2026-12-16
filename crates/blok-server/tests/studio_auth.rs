//! `serve --studio`: Studio reads every run, signals and resumes them, so a valid token is not
//! enough. Only a token with the scope `blok:studio` gets in; an app's own `admin` role does not.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use blok_domain::Principal;
use blok_engine::{EngineBuilder, RunJournal, TraceStore};
use blok_http::{Authenticator, HttpRequest};
use blok_server::{BlokServerBuilder, ServerConfig};
use blok_store_memory::MemoryStore;
use tower::ServiceExt;

/// `Bearer customer` is an app user with the app's `admin` role; `Bearer operator` holds the scope.
struct Tokens;

#[async_trait]
impl Authenticator for Tokens {
    async fn authenticate(&self, req: &HttpRequest) -> Option<Principal> {
        let (roles, scopes) = match req.headers.get("authorization")?.first()? {
            "Bearer customer" => (vec!["admin".to_owned()], vec!["orders:read".to_owned()]),
            "Bearer operator" => (vec![], vec!["blok:studio".to_owned()]),
            _ => return None,
        };
        Some(Principal {
            subject: "usr_1".to_owned(),
            tenant_id: None,
            roles,
            scopes,
            claims: BTreeMap::new(),
        })
    }
}

#[tokio::test]
async fn only_a_token_with_the_studio_scope_reads_runs() {
    let store = Arc::new(MemoryStore::new());
    let (engine, shapes) = EngineBuilder::new().build().unwrap();
    let app = BlokServerBuilder::new(Arc::new(engine), vec![], shapes)
        .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
        .trace_store(store as Arc<dyn TraceStore>)
        .config(ServerConfig {
            studio_require_auth: true,
            enforce_runtime_readiness: false,
            ..ServerConfig::default()
        })
        .authenticator(Arc::new(Tokens))
        .build()
        .unwrap()
        .into_router();
    for (token, expected) in [
        (None, StatusCode::UNAUTHORIZED),
        (Some("Bearer customer"), StatusCode::FORBIDDEN),
        (Some("Bearer operator"), StatusCode::OK),
    ] {
        let mut req = Request::builder().uri("/__blok/api/runs");
        if let Some(token) = token {
            req = req.header("authorization", token);
        }
        let res = app
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), expected, "{token:?}");
    }
}
