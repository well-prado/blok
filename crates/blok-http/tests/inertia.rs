//! The Inertia v3 protocol on a route with `"response": { "page": .. }` or `"redirect"`, ported
//! from BLOK 2's `nodes/web/inertia/test/inertia.test.ts` and `vite-assets.test.ts`.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use blok_domain::Workflow;
use blok_engine::{Engine, EngineBuilder};
use blok_http::inertia::{APP_MARKER, serialize_page};
use blok_http::{
    AnswerOptions, HeaderValue, HttpAnswer, HttpRequest, Inertia, answer, http_binding,
};
use serde_json::{Value, json};

const PROPS: &str = r#"{ "order": { "id": "${request.params.id}", "total": 42,
    "items": [{ "sku": "a" }], "note": "${request.query.note}" },
    "user": { "name": "Ana", "email": "ana@x.io" } }"#;

fn workflow(method: &str, response: &Value) -> Workflow {
    serde_json::from_value(json!({
        "name": "orders-show", "version": "1.0.0",
        "trigger": { "http": { "method": method, "path": "/orders/:id" } },
        "steps": [{ "name": "props", "node": "data/map@1",
            "inputs": serde_json::from_str::<Value>(PROPS).unwrap() }],
        "result": "${props}",
        "response": response
    }))
    .unwrap()
}

struct Route {
    engine: Engine,
    wf: Workflow,
}

fn route(method: &str, response: &Value) -> Route {
    let wf = workflow(method, response);
    let (engine, _) = EngineBuilder::new()
        .workflow("workflows/orders-show@1", wf.clone())
        .build()
        .unwrap();
    Route { engine, wf }
}

fn page_route() -> Route {
    route("GET", &json!({ "page": "Orders/Show" }))
}

fn request(method: &str, headers: &[(&str, &str)], note: &str) -> HttpRequest {
    HttpRequest {
        method: method.to_owned(),
        params: json!({ "id": "7" }),
        query: json!({ "note": note }),
        headers: headers
            .iter()
            .map(|(k, v)| ((*k).to_owned(), HeaderValue::Single((*v).to_owned())))
            .collect(),
        ..HttpRequest::default()
    }
}

async fn call(route: &Route, req: &HttpRequest, setup: Option<Inertia>) -> HttpAnswer {
    let binding = http_binding("workflows/orders-show@1", &route.wf, &BTreeMap::new())
        .unwrap()
        .unwrap();
    let options = AnswerOptions {
        url: Some("/orders/7?tab=items".to_owned()),
        inertia: setup.map(Arc::new),
        ..AnswerOptions::default()
    };
    answer(&binding, &route.engine, req, &options).await
}

fn header<'a>(ans: &'a HttpAnswer, name: &str) -> Option<&'a str> {
    ans.headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn text(ans: &HttpAnswer) -> String {
    String::from_utf8(ans.raw_body.clone().unwrap()).unwrap()
}

/// The page object the browser's `JSON.parse` reads out of the boot `<script>`.
fn boot_page(html: &str) -> Value {
    let start = html.find("data-page=\"app\">").unwrap() + "data-page=\"app\">".len();
    let end = start + html[start..].find("</script>").unwrap();
    serde_json::from_str(&html[start..end]).unwrap()
}

/// A fresh directory for the client build's files.
fn build_dir(files: &[(&str, &str)]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "blok-inertia-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    for (name, text) in files {
        std::fs::write(dir.join(name), text).unwrap();
    }
    dir
}

#[tokio::test]
async fn a_first_visit_gets_the_shell_with_the_page_in_a_script_tag() {
    let ans = call(&page_route(), &request("GET", &[], "x/y"), None).await;
    assert_eq!(ans.status, 200);
    assert_eq!(
        header(&ans, "content-type"),
        Some("text/html; charset=utf-8")
    );
    assert_eq!(header(&ans, "vary"), Some("X-Inertia"));
    assert_eq!(header(&ans, "x-inertia"), None);
    let html = text(&ans);
    assert!(
        html.contains("<div id=\"app\"></div><script type=\"application/json\" data-page=\"app\">")
    );
    assert!(
        html.contains(r"x\/y"),
        "`/` is escaped in the page JSON: {html}"
    );
    assert!(!html.contains(APP_MARKER));
    let page = boot_page(&html);
    assert_eq!(page["component"], "Orders/Show");
    assert_eq!(page["url"], "/orders/7?tab=items");
    assert_eq!(page["version"], "");
    assert_eq!(page["props"]["order"]["note"], "x/y");
    assert_eq!(page["props"]["errors"], json!({}));
}

#[tokio::test]
async fn props_cannot_break_out_of_the_script_element() {
    let evil = "</script><script>alert(1)</script><!-- \u{2028}";
    let ans = call(&page_route(), &request("GET", &[], evil), None).await;
    let html = text(&ans);
    assert!(!html.contains("</script><script>alert"), "{html}");
    assert!(!html.contains("<!--"), "{html}");
    assert_eq!(boot_page(&html)["props"]["order"]["note"], evil);
    let text = serialize_page(&json!({ "a": "\u{2028}\u{2029}<" }));
    let escaped = format!("{{\"a\":\"{0}u2028{0}u2029{0}u003C\"}}", '\\');
    assert_eq!(text, escaped);
}

#[tokio::test]
async fn an_inertia_visit_gets_the_page_object_and_always_an_errors_bag() {
    let ans = call(
        &page_route(),
        &request("GET", &[("x-inertia", "true")], "n"),
        None,
    )
    .await;
    assert_eq!(ans.status, 200);
    assert_eq!(header(&ans, "x-inertia"), Some("true"));
    assert_eq!(header(&ans, "vary"), Some("X-Inertia"));
    assert!(ans.raw_body.is_none());
    assert_eq!(ans.body["component"], "Orders/Show");
    assert_eq!(ans.body["url"], "/orders/7?tab=items");
    assert_eq!(ans.body["props"]["errors"], json!({}));
    assert_eq!(ans.body["props"]["user"]["name"], "Ana");
}

#[tokio::test]
async fn a_stale_client_gets_409_on_a_get_and_reloads() {
    let dir = build_dir(&[(".blok-asset-version", "v2\n")]);
    let setup = || Some(Inertia::new(None, Some(dir.clone())).unwrap());
    let stale = [("x-inertia", "true"), ("x-inertia-version", "v1")];
    let ans = call(&page_route(), &request("GET", &stale, "n"), setup()).await;
    assert_eq!(ans.status, 409);
    assert_eq!(
        header(&ans, "x-inertia-location"),
        Some("/orders/7?tab=items")
    );
    assert_eq!(header(&ans, "x-inertia-version"), Some("v2"));
    assert_eq!(
        header(&ans, "x-inertia"),
        None,
        "a 409 with X-Inertia is a protocol error"
    );

    let post = route("POST", &json!({ "page": "Orders/Show" }));
    let ans = call(&post, &request("POST", &stale, "n"), setup()).await;
    assert_eq!(ans.status, 200, "never on a non-GET");
    let current = [("x-inertia", "true"), ("x-inertia-version", "v2")];
    let ans = call(&page_route(), &request("GET", &current, "n"), setup()).await;
    assert_eq!((ans.status, &ans.body["version"]), (200, &json!("v2")));
    let ans = call(
        &page_route(),
        &request("GET", &[("x-inertia", "true")], "n"),
        setup(),
    )
    .await;
    assert_eq!(
        ans.status, 200,
        "a client that sends no version is not stale"
    );
}

#[tokio::test]
async fn a_partial_reload_narrows_then_removes_and_keeps_errors() {
    let route = page_route();
    let partial = |data: &'static str, except: &'static str, component: &'static str| {
        let mut h = vec![
            ("x-inertia", "true"),
            ("x-inertia-partial-component", component),
        ];
        if !data.is_empty() {
            h.push(("x-inertia-partial-data", data));
        }
        if !except.is_empty() {
            h.push(("x-inertia-partial-except", except));
        }
        request("GET", &h, "n")
    };
    let props = |ans: HttpAnswer| ans.body["props"].clone();

    let other = props(call(&route, &partial("user", "", "Orders/Index"), None).await);
    assert!(
        other["order"].is_object(),
        "another component's partial headers are ignored"
    );

    let only = props(call(&route, &partial("user", "", "Orders/Show"), None).await);
    assert_eq!(
        only,
        json!({ "user": { "name": "Ana", "email": "ana@x.io" }, "errors": {} })
    );

    let both = props(
        call(
            &route,
            &partial("user, order", "order", "Orders/Show"),
            None,
        )
        .await,
    );
    assert_eq!(
        both.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["errors", "user"]
    );

    let dot = props(
        call(
            &route,
            &partial("user.name, order.nope", "", "Orders/Show"),
            None,
        )
        .await,
    );
    assert_eq!(dot, json!({ "user": { "name": "Ana" }, "errors": {} }));

    let drop = props(
        call(
            &route,
            &partial("", "user.email,order", "Orders/Show"),
            None,
        )
        .await,
    );
    assert_eq!(drop, json!({ "user": { "name": "Ana" }, "errors": {} }));
}

#[tokio::test]
async fn a_redirect_is_302_and_303_after_a_write() {
    for (method, status) in [
        ("GET", 302),
        ("POST", 302),
        ("PUT", 303),
        ("PATCH", 303),
        ("DELETE", 303),
    ] {
        let r = route(
            method,
            &json!({ "redirect": "/orders/${request.params.id}" }),
        );
        let ans = call(&r, &request(method, &[("x-inertia", "true")], "n"), None).await;
        assert_eq!(ans.status, status, "{method}");
        assert_eq!(header(&ans, "location"), Some("/orders/7"));
        assert_eq!(ans.raw_body.as_deref(), Some(&[][..]));
    }
}

#[tokio::test]
async fn a_redirect_to_a_fragment_tells_the_client_to_keep_it() {
    let r = route(
        "POST",
        &json!({ "redirect": "/orders/${request.params.id}#items" }),
    );
    let ans = call(&r, &request("POST", &[("x-inertia", "true")], "n"), None).await;
    assert_eq!(ans.status, 409);
    assert_eq!(header(&ans, "x-inertia-redirect"), Some("/orders/7#items"));
    assert_eq!(header(&ans, "location"), None);
    let prefetch = [("x-inertia", "true"), ("purpose", "prefetch")];
    let ans = call(&r, &request("POST", &prefetch, "n"), None).await;
    assert_eq!(
        (ans.status, header(&ans, "location")),
        (302, Some("/orders/7#items"))
    );
    let ans = call(&r, &request("POST", &[], "n"), None).await;
    assert_eq!(
        ans.status, 302,
        "a plain browser form post keeps the fragment itself"
    );
}

#[tokio::test]
async fn a_redirect_never_leaves_the_site() {
    for to in [
        "//evil.example",
        "https://evil.example",
        "/\\evil.example",
        "${request.query.note}",
    ] {
        let r = route("POST", &json!({ "redirect": to }));
        let ans = call(&r, &request("POST", &[], "//evil.example"), None).await;
        assert_eq!(ans.status, 500, "{to}");
        assert_eq!(header(&ans, "location"), None, "{to}");
    }
    let r = route("POST", &json!({ "redirect": "${request.query.missing}" }));
    let ans = call(&r, &request("POST", &[], "n"), None).await;
    assert_eq!(
        ans.status, 200,
        "a redirect that renders to nothing answers the result"
    );
}

#[tokio::test]
async fn a_build_descriptor_puts_preloads_styles_and_the_entry_in_the_head() {
    let descriptor = r#"{ "mode": "build", "entry": "assets/app-1.js",
        "css": ["assets/app-1.css"], "imports": ["assets/vendor-1.js"], "framework": "react" }"#;
    let dir = build_dir(&[(".blok-vite.json", descriptor)]);
    let setup = Inertia::new(None, Some(dir)).unwrap();
    let html = text(&call(&page_route(), &request("GET", &[], "n"), Some(setup)).await);
    let at = |needle: &str| {
        html.find(needle)
            .unwrap_or_else(|| panic!("{needle} in {html}"))
    };
    let preload = at(r#"<link rel="modulepreload" href="/assets/vendor-1.js" />"#);
    let style = at(r#"<link rel="stylesheet" href="/assets/app-1.css" />"#);
    let entry = at(r#"<script type="module" src="/assets/app-1.js"></script>"#);
    assert!(preload < style && style < entry && entry < at("</head>"));
    assert!(
        !html.contains("@react-refresh"),
        "no refresh preamble without a dev server"
    );
}

#[tokio::test]
async fn a_dev_descriptor_loads_from_the_vite_server() {
    let descriptor = r#"{ "mode": "dev", "devUrl": "http://localhost:5173/",
        "entry": "/src/app.tsx", "framework": "react" }"#;
    let dir = build_dir(&[(".blok-vite.json", descriptor)]);
    let setup = Inertia::new(None, Some(dir.clone())).unwrap();
    let html = text(&call(&page_route(), &request("GET", &[], "n"), Some(setup)).await);
    let preamble = html.find("http://localhost:5173/@react-refresh").unwrap();
    let client = html
        .find(r#"src="http://localhost:5173/@vite/client""#)
        .unwrap();
    let entry = html
        .find(r#"src="http://localhost:5173/src/app.tsx""#)
        .unwrap();
    assert!(preamble < client && client < entry);

    std::fs::write(
        dir.join(".blok-vite.json"),
        descriptor.replace("react", "vue"),
    )
    .unwrap();
    let setup = Inertia::new(None, Some(dir)).unwrap();
    let html = text(&call(&page_route(), &request("GET", &[], "n"), Some(setup)).await);
    assert!(
        !html.contains("@react-refresh"),
        "the preamble is React's alone"
    );
}

#[tokio::test]
async fn a_missing_or_broken_descriptor_still_renders_the_page() {
    for files in [&[][..], &[(".blok-vite.json", "{ not json")][..]] {
        let setup = Inertia::new(None, Some(build_dir(files))).unwrap();
        let ans = call(&page_route(), &request("GET", &[], "n"), Some(setup)).await;
        let html = text(&ans);
        assert_eq!(ans.status, 200);
        assert!(!html.contains("<script type=\"module\""));
        assert!(!html.contains("<!--blok:"), "no marker leaks into the HTML");
        assert_eq!(boot_page(&html)["component"], "Orders/Show");
    }
}

#[tokio::test]
async fn a_custom_shell_must_hold_the_app_marker() {
    let err = Inertia::new(Some("<html><body></body></html>".to_owned()), None).unwrap_err();
    assert!(err.contains(APP_MARKER), "{err}");
    let shell = format!("<html><head><title>Shop</title></head><body>{APP_MARKER}</body></html>");
    let setup = Inertia::new(Some(shell), None).unwrap();
    let html = text(&call(&page_route(), &request("GET", &[], "n"), Some(setup)).await);
    assert!(html.starts_with("<html><head><title>Shop</title></head><body><div id=\"app\">"));
}

#[test]
fn the_checker_refuses_a_bad_component_and_an_unknown_redirect_value() {
    let problems = |response: Value| {
        let wf = workflow("GET", &response);
        EngineBuilder::new()
            .workflow("workflows/orders-show@1", wf)
            .build()
            .err()
            .map(|e| e.join("\n"))
            .unwrap_or_default()
    };
    assert_eq!(problems(json!({ "page": "Orders/Show" })), "");
    for bad in ["", "Orders//Show", "../Show", "Orders Show"] {
        let msg = problems(json!({ "page": bad }));
        assert!(msg.contains("is not a component name"), "{bad}: {msg}");
    }
    let msg = problems(json!({ "redirect": "/orders/${nope.id}" }));
    assert!(msg.contains("response redirect"), "{msg}");
}

// --- Part 2: deferred, optional, once, merge and scroll props (BLOK 2's page-step,
// page-merge-once and page-scroll tests). ---

const RULES: &str = r#"{ "deferred": { "default": ["stats"] }, "optional": ["audit"],
    "once": ["plans"], "merge": ["feed"], "matchOn": ["feed.id"], "scroll": ["posts"] }"#;

/// A page whose `stats` step runs only when the visit ships it, and whose `asked` prop shows
/// `request.wants`.
fn props_route() -> Route {
    let wf: Workflow = serde_json::from_value(json!({
        "name": "orders-show", "version": "1.0.0",
        "trigger": { "http": { "method": "GET", "path": "/orders/:id" } },
        "steps": [
            { "name": "stats", "node": "data/map@1", "if": "${request.wants.stats}",
              "inputs": { "total": 3 } },
            { "name": "props", "node": "data/map@1", "inputs": {
                "asked": "${request.wants}", "audit": "a", "plans": ["free"], "feed": [{ "id": 1 }],
                "posts": { "data": [{ "id": 9 }], "previousPage": null, "nextPage": 2, "currentPage": 1 }
            } }
        ],
        "result": { "stats": "${stats.total}", "asked": "${props.asked}", "audit": "${props.audit}",
            "plans": "${props.plans}", "feed": "${props.feed}", "posts": "${props.posts}" },
        "response": { "page": "Orders/Show", "props": serde_json::from_str::<Value>(RULES).unwrap() }
    }))
    .unwrap();
    let (engine, _) = EngineBuilder::new()
        .workflow("workflows/orders-show@1", wf.clone())
        .build()
        .unwrap();
    Route { engine, wf }
}

/// An Inertia visit; `partial` headers make it a partial reload of `Orders/Show`.
async fn visit(partial: &[(&str, &str)]) -> Value {
    let mut headers = vec![("x-inertia", "true")];
    if !partial.is_empty() {
        headers.push(("x-inertia-partial-component", "Orders/Show"));
    }
    headers.extend_from_slice(partial);
    let ans = call(&props_route(), &request("GET", &headers, ""), None).await;
    assert_eq!(ans.status, 200, "{}", ans.body);
    ans.body
}

#[tokio::test]
async fn a_full_visit_holds_back_deferred_and_optional_props_and_announces_the_groups() {
    let page = visit(&[]).await;
    let props = &page["props"];
    assert_eq!(
        props["asked"],
        json!({ "stats": false, "audit": false, "plans": true })
    );
    assert!(
        props.get("stats").is_none() && props.get("audit").is_none(),
        "{props}"
    );
    assert_eq!(props["plans"], json!(["free"]));
    assert_eq!(page["deferredProps"], json!({ "default": ["stats"] }));
    assert_eq!(
        page["onceProps"],
        json!({ "plans": { "prop": "plans", "expiresAt": null } })
    );
    assert_eq!(
        page["scrollProps"],
        json!({ "posts": { "pageName": "page", "previousPage": null, "nextPage": 2,
            "currentPage": 1, "reset": false } })
    );
    // A full visit replaces every prop, so it carries no merge labels.
    assert!(page.get("mergeProps").is_none() && page.get("matchPropsOn").is_none());
}

#[tokio::test]
async fn the_partial_reload_for_a_group_runs_its_step_and_labels_the_merges() {
    let page = visit(&[("x-inertia-partial-data", "stats")]).await;
    assert_eq!(page["props"], json!({ "stats": 3, "errors": {} }));
    assert!(page.get("deferredProps").is_none(), "{page}");
    assert_eq!(page["mergeProps"], json!(["feed", "posts.data"]));
    assert_eq!(page["matchPropsOn"], json!(["feed.id"]));
    // An optional prop ships only when a reload names it.
    let page = visit(&[("x-inertia-partial-data", "audit,asked")]).await;
    assert_eq!(page["props"]["audit"], "a");
    assert_eq!(page["props"]["asked"]["stats"], false);
}

#[tokio::test]
async fn a_once_prop_the_client_holds_is_left_out_but_keeps_its_entry() {
    let held = ("x-inertia-except-once-props", "plans");
    let page = visit(&[]).await;
    assert_eq!(page["props"]["plans"], json!(["free"]));
    let headers = [("x-inertia", "true"), held];
    let ans = call(&props_route(), &request("GET", &headers, ""), None).await;
    assert!(ans.body["props"].get("plans").is_none(), "{}", ans.body);
    assert_eq!(ans.body["props"]["asked"]["plans"], false);
    assert_eq!(ans.body["onceProps"]["plans"]["prop"], "plans");
    // A reload that names the prop wins over the header.
    let page = visit(&[("x-inertia-partial-data", "plans"), held]).await;
    assert_eq!(page["props"]["plans"], json!(["free"]));
    // A reload that names nothing ships it, unless the client holds it.
    let page = visit(&[("x-inertia-partial-except", "asked"), held]).await;
    assert!(page["props"].get("plans").is_none(), "{page}");
}

#[tokio::test]
async fn a_reset_drops_the_merge_labels_and_prepend_intent_moves_the_scroll_list() {
    let page = visit(&[("x-inertia-reset", "feed,posts")]).await;
    assert!(page.get("mergeProps").is_none(), "{page}");
    assert!(page.get("matchPropsOn").is_none(), "{page}");
    assert_eq!(page["scrollProps"]["posts"]["reset"], true);
    let page = visit(&[("x-inertia-infinite-scroll-merge-intent", "prepend")]).await;
    assert_eq!(page["mergeProps"], json!(["feed"]));
    assert_eq!(page["prependProps"], json!(["posts.data"]));
}

#[test]
fn the_checker_refuses_props_on_a_route_with_no_page() {
    let wf = workflow("GET", &json!({ "props": { "once": ["plans"] } }));
    let problems = EngineBuilder::new()
        .workflow("workflows/orders-show@1", wf)
        .build()
        .err()
        .map(|e| e.join("\n"))
        .unwrap_or_default();
    assert!(problems.contains("only a page has props"), "{problems}");
}
