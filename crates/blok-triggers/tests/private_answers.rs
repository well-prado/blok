//! BLOK-762: no cache on the way may keep what a route with `auth` answers, an error included, nor
//! an answer that sets a cookie. What the route says of caches stays, and so does a public route.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::Request;
use blok_domain::{Principal, Workflow};
use blok_engine::EngineBuilder;
use blok_http::{Authenticator, HttpRequest, http_binding};
use blok_triggers::{AxumHttpConfig, build_http_router};
use serde_json::{Value, json};
use tower::ServiceExt;

const PRIVATE: &str = "private, no-store";

struct KnownToken;

#[async_trait]
impl Authenticator for KnownToken {
    async fn authenticate(&self, req: &HttpRequest) -> Option<Principal> {
        let known = ["authorization", "cookie"]
            .iter()
            .filter_map(|name| req.headers.get(*name)?.first())
            .any(|value| value == "Bearer t" || value == "blok_session=t");
        known.then(|| serde_json::from_value(json!({ "subject": "ana" })).unwrap())
    }
}

/// `GET <path>` with this `auth` and `response`.
fn app(routes: &[(&str, Option<&str>, Value)]) -> Router {
    let mut engine = EngineBuilder::new();
    let mut bindings = Vec::new();
    for (i, (path, auth, response)) in routes.iter().enumerate() {
        let mut http = json!({ "method": "GET", "path": path, "errors": { "not_found": 404 } });
        if let Some(mode) = auth {
            http["auth"] = json!({ "mode": mode });
        }
        let wf = json!({ "name": "r", "trigger": { "http": http },
            "steps": [{ "fail": "not_found", "message": "None", "if": "${request.query.gone} == \"1\"" }],
            "result": { "ok": true }, "response": response });
        let id = format!("workflows/r{i}@1");
        let wf: Workflow = serde_json::from_value(wf).unwrap();
        bindings.extend(http_binding(&id, &wf, &BTreeMap::new()).unwrap());
        engine = engine.workflow(id, wf);
    }
    let config = AxumHttpConfig {
        authenticator: Some(Arc::new(KnownToken)),
        ..AxumHttpConfig::default()
    };
    build_http_router(bindings, &Arc::new(engine.build().unwrap().0), &config)
}

/// The status and every `cache-control` of `GET uri`, signed in as `who` says.
async fn get(app: &Router, uri: &str, who: Option<(&str, &str)>) -> (u16, Vec<String>) {
    let mut req = Request::builder().method("GET").uri(uri);
    if let Some((name, value)) = who {
        req = req.header(name, value);
    }
    let res = app.clone().oneshot(req.body(Body::empty()).unwrap());
    let res = res.await.unwrap();
    let said = res.headers().get_all("cache-control").iter();
    let said = said.map(|v| v.to_str().unwrap().to_owned()).collect();
    (res.status().as_u16(), said)
}

#[tokio::test]
async fn an_answer_to_a_caller_is_kept_by_no_cache() {
    let app = app(&[
        ("/mine", Some("required"), json!({})),
        ("/maybe", Some("optional"), json!({})),
    ]);
    let (cookie, bearer) = (("cookie", "blok_session=t"), ("authorization", "Bearer t"));
    for (uri, who, status) in [
        ("/mine", Some(cookie), 200),
        ("/mine", Some(bearer), 200),
        ("/mine", None, 401),
        ("/mine?gone=1", Some(cookie), 404),
        ("/maybe", Some(cookie), 200),
        // A cache would hand this one to somebody who is signed in.
        ("/maybe", None, 200),
    ] {
        let expected = (status, vec![PRIVATE.to_owned()]);
        assert_eq!(get(&app, uri, who).await, expected, "{uri} {who:?}");
    }
}

#[tokio::test]
async fn what_the_route_says_of_caches_stays() {
    let said = json!({ "headers": { "Cache-Control": "private, max-age=60" } });
    let app = app(&[("/mine", Some("required"), said)]);
    let who = Some(("cookie", "blok_session=t"));
    let (status, got) = get(&app, "/mine", who).await;
    assert_eq!((status, got), (200, vec!["private, max-age=60".to_owned()]));
}

#[tokio::test]
async fn a_public_route_says_nothing_unless_it_sets_a_cookie() {
    let app = app(&[
        ("/open", None, json!({})),
        ("/named", Some("public"), json!({})),
        (
            "/enter",
            None,
            json!({ "cookies": { "sid": { "value": "s" } } }),
        ),
    ]);
    for uri in ["/open", "/named", "/open?gone=1"] {
        assert_eq!(get(&app, uri, None).await.1, Vec::<String>::new(), "{uri}");
    }
    let expected = (200, vec![PRIVATE.to_owned()]);
    assert_eq!(get(&app, "/enter", None).await, expected);
}
