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
use blok_http::{PageRenderer, Rendered};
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
    Box::pin(call_at(route, req, setup, "/orders/7?tab=items")).await
}

async fn call_at(
    route: &Route,
    req: &HttpRequest,
    setup: Option<Inertia>,
    url: &str,
) -> HttpAnswer {
    let binding = http_binding("workflows/orders-show@1", &route.wf, &BTreeMap::new())
        .unwrap()
        .unwrap();
    let options = AnswerOptions {
        url: Some(url.to_owned()),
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

/// A fresh directory for the client build's files: a counter, not the clock, names it (macOS
/// gives microseconds, and two tests running at once took the same directory).
fn build_dir(files: &[(&str, &str)]) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("blok-inertia-{}-{n}", std::process::id()));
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
        // The caller's off-site value is refused as its own fault (BLOK-176), not a 500.
        assert_eq!(ans.status, 400, "{to}");
        assert_eq!(ans.body["error"], "invalid_input", "{to}");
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
    // BLOK-254: before the bundle, so it sees the bundle fail to load.
    let errors = at(r#"<script src="/.well-known/blok/page-errors.js?v="#);
    assert!(errors < preload);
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

// --- Part 3: flash, a failed form's errors, shared props, error pages, cross-origin writes
// (BLOK 2's flash, shared, error-pages and security tests). ---

fn route_of(wf: Value) -> Route {
    let wf: Workflow = serde_json::from_value(wf).unwrap();
    let (engine, _) = EngineBuilder::new()
        .workflow("workflows/orders-show@1", wf.clone())
        .build()
        .unwrap();
    Route { engine, wf }
}

/// A route that fails with `email_taken` (409, on the `email` field) when the note is `taken`,
/// and `order_gone` (404) when it is `gone`.
fn failing(method: &str, response: &Value) -> Route {
    route_of(json!({
        "name": "orders-show", "version": "1.0.0",
        "trigger": { "http": { "method": method, "path": "/orders/:id",
            "errors": { "email_taken": 409, "order_gone": 404 } } },
        "steps": [
            { "fail": "email_taken", "message": "Esse e-mail já tem conta.", "field": "email",
              "if": "${request.query.note} == 'taken'" },
            { "fail": "order_gone", "message": "<b>Nenhum</b> pedido.",
              "if": "${request.query.note} == 'gone'" },
            { "name": "props", "node": "data/map@1", "inputs": { "ok": true } }
        ],
        "result": "${props}",
        "response": response
    }))
}

fn set_cookie(ans: &HttpAnswer) -> String {
    let line = header(ans, "set-cookie").unwrap();
    line.split(';').next().unwrap().to_owned()
}

#[tokio::test]
async fn a_flash_rides_a_signed_cookie_to_the_next_page_once() {
    let setup = Inertia::default().with_secret(b"s3cret");
    let save = route(
        "POST",
        &json!({ "redirect": "/orders/7", "flash": { "success": "Pedido ${request.params.id} salvo." } }),
    );
    let ans = call(&save, &request("POST", &[], ""), Some(setup.clone())).await;
    assert_eq!(ans.status, 302);
    let cookie = set_cookie(&ans);
    assert!(cookie.starts_with("blok_flash="), "{cookie}");
    let show = |cookie: &str| request("GET", &[("x-inertia", "true"), ("cookie", cookie)], "");
    let ans = call(&page_route(), &show(&cookie), Some(setup.clone())).await;
    assert_eq!(ans.body["flash"], json!({ "success": "Pedido 7 salvo." }));
    assert_eq!(
        header(&ans, "set-cookie"),
        Some("blok_flash=; Max-Age=0; Path=/; HttpOnly; Secure; SameSite=Lax")
    );
    // An object keeps its shape: what the form was sent with, to fill it again (BLOK-338).
    let typed = route(
        "POST",
        &json!({ "redirect": "/orders/7", "flash": {
            "form": { "id": "${request.params.id}", "tags": ["a", "${request.params.id}"], "n": 3 },
            "gone": "${request.query.nothing}" } }),
    );
    let ans = call(&typed, &request("POST", &[], ""), Some(setup.clone())).await;
    let ans = call(&page_route(), &show(&set_cookie(&ans)), Some(setup.clone())).await;
    assert_eq!(
        ans.body["flash"],
        json!({ "form": { "id": "7", "tags": ["a", "7"], "n": 3 } })
    );
    // A forged signature, or another app's key, shows nothing.
    let (body, _) = cookie.split_once('.').unwrap();
    let forged = format!("{body}.AAAA");
    let ans = call(&page_route(), &show(&forged), Some(setup)).await;
    assert!(ans.body.get("flash").is_none(), "{}", ans.body);
    let other = Inertia::default().with_secret(b"other");
    let ans = call(&page_route(), &show(&cookie), Some(other)).await;
    assert!(ans.body.get("flash").is_none(), "{}", ans.body);
}

#[tokio::test]
async fn a_failed_form_goes_back_with_its_error_under_the_field() {
    let setup = Inertia::default().with_secret(b"s3cret");
    let form = failing("POST", &json!({ "redirect": "/orders/7" }));
    let sent = [
        ("x-inertia", "true"),
        ("referer", "https://shop.test/signup?step=2"),
        ("host", "shop.test"),
        ("x-inertia-error-bag", "signup"),
    ];
    let ans = call(&form, &request("POST", &sent, "taken"), Some(setup.clone())).await;
    assert_eq!(
        (ans.status, header(&ans, "location")),
        (302, Some("/signup?step=2"))
    );
    let cookie = set_cookie(&ans);
    let next = request("GET", &[("x-inertia", "true"), ("cookie", &cookie)], "");
    let ans = call(&page_route(), &next, Some(setup.clone())).await;
    assert_eq!(
        ans.body["props"]["errors"],
        json!({ "signup": { "email": "Esse e-mail já tem conta." } })
    );
    // From another site's page it goes back home; after a PUT, with 303.
    let put = failing("PUT", &json!({ "redirect": "/orders/7" }));
    let off = [
        ("x-inertia", "true"),
        ("referer", "https://shop.test.evil.test/x"),
        ("host", "shop.test"),
    ];
    let ans = call(&put, &request("PUT", &off, "taken"), Some(setup.clone())).await;
    assert_eq!((ans.status, header(&ans, "location")), (303, Some("/")));
    // Not an Inertia visit: the JSON error, as before.
    let ans = call(&form, &request("POST", &[], "taken"), Some(setup)).await;
    assert_eq!(
        (ans.status, &ans.body["error"]),
        (409, &json!("email_taken"))
    );
}

#[tokio::test]
async fn shared_props_join_every_page_and_the_result_wins() {
    let shared = route(
        "GET",
        &json!({ "page": "Orders/Show", "share": {
            "app": "Loja", "user": "${request.query.note}", "none": "${request.query.nada}" } }),
    );
    let ans = call(
        &shared,
        &request("GET", &[("x-inertia", "true")], "x"),
        None,
    )
    .await;
    assert_eq!(ans.body["props"]["app"], "Loja");
    assert_eq!(ans.body["props"]["user"]["name"], "Ana");
    assert!(ans.body["props"].get("none").is_none(), "{}", ans.body);
    let wf = workflow("GET", &json!({ "share": { "app": "Loja" } }));
    let problems = EngineBuilder::new()
        .workflow("workflows/orders-show@1", wf)
        .build()
        .err()
        .map(|e| e.join("\n"))
        .unwrap_or_default();
    assert!(problems.contains("only a page has props"), "{problems}");
}

#[tokio::test]
async fn a_failed_page_renders_the_error_page_or_plain_html() {
    let page = failing("GET", &json!({ "page": "Orders/Show" }));
    let setup = Inertia::default()
        .with_error_page(Some("Errors/Show".to_owned()))
        .unwrap();
    let visit = request("GET", &[("x-inertia", "true")], "gone");
    let ans = call(&page, &visit, Some(setup.clone())).await;
    assert_eq!(
        (ans.status, &ans.body["component"]),
        (404, &json!("Errors/Show"))
    );
    assert_eq!(
        ans.body["props"],
        json!({ "status": 404, "error": "order_gone", "message": "<b>Nenhum</b> pedido.", "errors": {} })
    );
    let ans = call(&page, &request("GET", &[], "gone"), Some(setup)).await;
    assert_eq!(ans.status, 404);
    assert_eq!(boot_page(&text(&ans))["component"], "Errors/Show");
    // Without an error page: plain, escaped HTML for a browser, JSON for an Inertia visit.
    let plain = Inertia::default();
    let ans = call(&page, &request("GET", &[], "gone"), Some(plain.clone())).await;
    assert_eq!(
        header(&ans, "content-type"),
        Some("text/html; charset=utf-8")
    );
    assert!(
        text(&ans).contains("<p>&lt;b&gt;Nenhum&lt;/b&gt; pedido.</p>"),
        "{}",
        text(&ans)
    );
    let ans = call(&page, &visit, Some(plain)).await;
    assert_eq!(ans.body["error"], "order_gone");
    assert!(
        Inertia::default()
            .with_error_page(Some("../x".to_owned()))
            .is_err()
    );
}

async fn status(
    route: &Route,
    method: &str,
    headers: &[(&str, &str)],
    setup: Option<Inertia>,
) -> u16 {
    call(route, &request(method, headers, ""), setup)
        .await
        .status
}

#[tokio::test]
async fn a_page_app_refuses_a_write_another_site_sent() {
    let form = route("POST", &json!({ "redirect": "/orders/7" }));
    let app = Some(Inertia::default());
    for (headers, want) in [
        (vec![], 302),
        (vec![("sec-fetch-site", "same-origin")], 302),
        (vec![("sec-fetch-site", "none")], 302),
        (vec![("sec-fetch-site", "cross-site")], 403),
        (vec![("sec-fetch-site", "same-site")], 403),
        (
            vec![("origin", "https://evil.test"), ("host", "shop.test")],
            403,
        ),
        (
            vec![("origin", "https://shop.test"), ("host", "shop.test")],
            302,
        ),
    ] {
        assert_eq!(
            status(&form, "POST", &headers, app.clone()).await,
            want,
            "{headers:?}"
        );
    }
    let cross = [("sec-fetch-site", "cross-site")];
    assert_eq!(status(&page_route(), "GET", &cross, app).await, 200);
    // An app without pages takes cross-origin writes that carry a token (CORS is its call)...
    assert_eq!(status(&form, "POST", &cross, None).await, 302);
    let bearer = [
        ("sec-fetch-site", "cross-site"),
        ("authorization", "Bearer x"),
        ("cookie", "a=b"),
    ];
    assert_eq!(status(&form, "POST", &bearer, None).await, 302);
    // ...but not one that would sign in with the browser's cookie.
    let cookie = [
        ("sec-fetch-site", "same-site"),
        ("cookie", "blok_session=t"),
    ];
    assert_eq!(status(&form, "POST", &cookie, None).await, 403);
    let own = [
        ("sec-fetch-site", "same-origin"),
        ("cookie", "blok_session=t"),
    ];
    assert_eq!(status(&form, "POST", &own, None).await, 302);
}

/// BLOK-477: a SAML provider's answer is a form another site posts, with this site's cookies.
#[tokio::test]
async fn a_route_for_any_site_takes_the_write_and_sees_no_cookie() {
    let wf: Workflow = serde_json::from_value(json!({
        "name": "saml/acs", "version": "1.0.0",
        "trigger": { "http": { "method": "POST", "path": "/acs", "fromAnySite": true } },
        "steps": [{ "name": "seen", "node": "data/map@1", "inputs": {
            "cookies": "${request.cookies}", "headers": "${request.headers}" } }],
        "result": "${seen}"
    }))
    .unwrap();
    let (engine, _) = EngineBuilder::new()
        .workflow("workflows/orders-show@1", wf.clone())
        .build()
        .unwrap();
    let route = Route { engine, wf };
    for site in ["same-site", "cross-site"] {
        let sent = [
            ("sec-fetch-site", site),
            ("cookie", "blok_session=t; sid=s"),
            ("authorization", "Basic dXNlcjpwYXNz"),
            ("x-kept", "yes"),
        ];
        for app in [None, Some(Inertia::default())] {
            let ans = call(&route, &request("POST", &sent, ""), app).await;
            assert_eq!(ans.status, 200, "{site}: {:?}", ans.body);
            assert_eq!(ans.body["cookies"], json!({}));
            assert_eq!(ans.body["headers"]["x-kept"], "yes");
            assert!(ans.body["headers"].get("cookie").is_none());
            assert!(ans.body["headers"].get("authorization").is_none());
        }
    }
}

// --- Part 5: a first visit rendered on the server (BLOK 2's ssr tests). ---

#[derive(Debug)]
struct Ssr(
    Result<Option<Rendered>, String>,
    std::sync::atomic::AtomicUsize,
);

#[async_trait::async_trait]
impl PageRenderer for Ssr {
    async fn render(&self, page: &Value) -> Result<Option<Rendered>, String> {
        self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(page["props"]["user"]["name"], "Ana", "{page}");
        self.0.clone()
    }
}

fn ssr(answer: Result<Option<Rendered>, String>) -> Arc<Ssr> {
    Arc::new(Ssr(answer, std::sync::atomic::AtomicUsize::new(0)))
}

#[tokio::test]
async fn a_first_visit_ships_the_page_rendered_on_the_server() {
    let rendered = Rendered {
        head: vec!["<title>Pedido 7</title>".to_owned()],
        body: "<div id=\"app\" data-server-rendered=\"true\">Ana</div>".to_owned(),
    };
    let server = ssr(Ok(Some(rendered)));
    let setup = Inertia::default().with_ssr(server.clone());
    let ans = call(
        &page_route(),
        &request("GET", &[], "x"),
        Some(setup.clone()),
    )
    .await;
    let html = text(&ans);
    assert_eq!(ans.status, 200);
    assert!(html.contains("<title>Pedido 7</title>"), "{html}");
    assert!(
        html.contains("<div id=\"app\" data-server-rendered=\"true\">Ana</div>"),
        "{html}"
    );
    assert!(!html.contains("<title data-inertia>"), "two titles: {html}");
    assert!(!html.contains("<div id=\"app\"></div>"), "{html}");
    // An Inertia visit is JSON for the client to render: the server renders nothing.
    let visit = request("GET", &[("x-inertia", "true")], "x");
    let ans = call(&page_route(), &visit, Some(setup)).await;
    assert_eq!(ans.body["component"], "Orders/Show");
    assert_eq!(server.1.load(std::sync::atomic::Ordering::SeqCst), 1);
    // A renderer that fails, or has none to render with, leaves the page to the browser.
    for answer in [Err("connection refused".to_owned()), Ok(None)] {
        let setup = Inertia::default().with_ssr(ssr(answer));
        let ans = call(&page_route(), &request("GET", &[], "x"), Some(setup)).await;
        assert_eq!(ans.status, 200);
        assert_eq!(boot_page(&text(&ans))["component"], "Orders/Show");
    }
}

#[tokio::test]
async fn a_location_leaves_the_site_with_a_409_for_an_inertia_visit() {
    let r = route(
        "POST",
        &json!({ "location": "https://pay.example/c/${request.params.id}" }),
    );
    let inertia = request("POST", &[("x-inertia", "true")], "");
    let ans = call(&r, &inertia, None).await;
    assert_eq!(
        (ans.status, header(&ans, "x-inertia-location")),
        (409, Some("https://pay.example/c/7"))
    );
    assert_eq!(
        header(&ans, "x-inertia"),
        None,
        "a 409 with X-Inertia is a protocol error"
    );
    let ans = call(&r, &request("POST", &[], ""), None).await;
    assert_eq!(
        (ans.status, header(&ans, "location")),
        (302, Some("https://pay.example/c/7"))
    );
    let put = route("PUT", &json!({ "location": "/orders/7" }));
    let ans = call(&put, &request("PUT", &[], ""), None).await;
    assert_eq!(
        (ans.status, header(&ans, "location")),
        (303, Some("/orders/7"))
    );
    for bad in [
        "javascript:alert(1)",
        "https://",
        "//evil.example",
        "https:///x",
    ] {
        let r = route("POST", &json!({ "location": bad }));
        let ans = call(&r, &request("POST", &[], ""), None).await;
        assert_eq!(ans.status, 500, "{bad}");
    }
}

#[tokio::test]
async fn the_page_object_lists_the_shared_props_it_carries() {
    let shared = route(
        "GET",
        &json!({ "page": "Orders/Show", "share": { "app": "Loja", "none": "${request.query.nada}" } }),
    );
    let ans = call(
        &shared,
        &request("GET", &[("x-inertia", "true")], "x"),
        None,
    )
    .await;
    assert_eq!(ans.body["sharedProps"], json!(["app"]));
    let ans = call(
        &page_route(),
        &request("GET", &[("x-inertia", "true")], "x"),
        None,
    )
    .await;
    assert!(ans.body.get("sharedProps").is_none(), "{}", ans.body);
}

fn private_page() -> Route {
    route_of(json!({
        "name": "orders-show", "version": "1.0.0",
        "trigger": { "http": { "method": "GET", "path": "/orders/:id",
            "auth": { "mode": "required" } } },
        "steps": [{ "name": "props", "node": "data/map@1", "inputs": { "ok": true } }],
        "result": "${props}",
        "response": { "page": "Orders/Show" }
    }))
}

#[tokio::test]
async fn a_page_route_sends_a_visitor_who_is_not_signed_in_to_the_login_page() {
    let login = || {
        Inertia::default()
            .with_login(Some("/login".to_owned()))
            .unwrap()
    };
    for headers in [vec![], vec![("x-inertia", "true")]] {
        let ans = call(
            &private_page(),
            &request("GET", &headers, ""),
            Some(login()),
        )
        .await;
        assert_eq!(
            (ans.status, header(&ans, "location")),
            (302, Some("/login?returnTo=/orders/7%3Ftab%3Ditems")),
            "{headers:?}"
        );
    }
    // The sign-in page learns which page was asked for (BLOK-282): one of this site, with a GET.
    for (method, url, to) in [
        (
            "GET",
            "/orders/7?tab=a b&x=1#top",
            "/login?returnTo=/orders/7%3Ftab%3Da%20b%26x%3D1%23top",
        ),
        ("GET", "//evil.example/x", "/login"),
        ("GET", "/\\evil.example", "/login"),
        ("POST", "/orders", "/login"),
    ] {
        let req = request(method, &[], "");
        let ans = call_at(&private_page(), &req, Some(login()), url).await;
        assert_eq!(header(&ans, "location"), Some(to), "{method} {url}");
    }
    // No login page: the error page, else plain HTML for a browser, never raw JSON.
    let ans = call(
        &private_page(),
        &request("GET", &[], ""),
        Some(Inertia::default()),
    )
    .await;
    assert_eq!(ans.status, 401);
    assert!(
        text(&ans).contains("<h1>Sign in to see this page</h1>"),
        "{}",
        text(&ans)
    );
    let errors = Inertia::default()
        .with_error_page(Some("Errors/Show".to_owned()))
        .unwrap();
    let inertia = request("GET", &[("x-inertia", "true")], "");
    let ans = call(&private_page(), &inertia, Some(errors)).await;
    assert_eq!(
        (
            ans.status,
            &ans.body["component"],
            &ans.body["props"]["status"]
        ),
        (401, &json!("Errors/Show"), &json!(401))
    );
    // Without Inertia, the JSON 401 as before.
    let ans = call(&private_page(), &request("GET", &[], ""), None).await;
    assert_eq!(
        (ans.status, &ans.body["error"]),
        (401, &json!("unauthenticated"))
    );
    let bad = Inertia::default().with_login(Some("https://evil.example".to_owned()));
    assert!(bad.is_err());
}

#[tokio::test]
async fn a_form_missing_fields_goes_back_with_an_error_under_each() {
    let setup = Inertia::default().with_secret(b"s3cret");
    let form = route_of(json!({
        "name": "orders-show", "version": "1.0.0",
        "trigger": { "http": { "method": "POST", "path": "/orders/:id" } },
        "steps": [{ "name": "props", "node": "validate/email@1",
            "inputs": { "email": "${request.body.email}" } }],
        "result": "${props}",
        "response": { "redirect": "/orders/7" }
    }));
    let sent = [("x-inertia", "true"), ("referer", "/signup")];
    let mut req = request("POST", &sent, "");
    req.body = json!({ "name": "Ana" });
    let ans = call(&form, &req, Some(setup.clone())).await;
    assert_eq!(
        (ans.status, header(&ans, "location")),
        (302, Some("/signup"))
    );
    let next = request(
        "GET",
        &[("x-inertia", "true"), ("cookie", &set_cookie(&ans))],
        "",
    );
    let ans = call(&page_route(), &next, Some(setup)).await;
    assert_eq!(
        ans.body["props"]["errors"],
        json!({ "email": "The email field is required." })
    );
}

#[tokio::test]
async fn a_form_its_body_schema_refuses_goes_back_with_the_error_under_the_field() {
    let setup = Inertia::default().with_secret(b"s3cret");
    let form = route_of(json!({
        "name": "orders-create", "version": "1.0.0",
        "trigger": { "http": { "method": "POST", "path": "/orders",
            "body": { "type": "object", "properties": { "title": { "type": "string", "minLength": 1 } },
                "required": ["title"] } } },
        "steps": [{ "name": "props", "node": "validate/email@1",
            "inputs": { "email": "${request.body.title}" } }],
        "result": "${props}",
        "response": { "redirect": "/orders" }
    }));
    let sent = [("x-inertia", "true"), ("referer", "/orders/new")];
    let mut req = request("POST", &sent, "");
    req.body = json!({ "note": "x" });
    let ans = call(&form, &req, Some(setup.clone())).await;
    assert_eq!(
        (ans.status, header(&ans, "location")),
        (302, Some("/orders/new"))
    );
    let next = request(
        "GET",
        &[("x-inertia", "true"), ("cookie", &set_cookie(&ans))],
        "",
    );
    let ans = call(&page_route(), &next, Some(setup)).await;
    let errors = &ans.body["props"]["errors"];
    assert!(errors["title"].as_str().is_some(), "{errors}");
    // Without Inertia, the JSON 422 with the field's error.
    let ans = call(&form, &req, None).await;
    assert_eq!(
        (ans.status, &ans.body["error"]),
        (422, &json!("invalid_request"))
    );
    assert!(ans.body["fields"]["title"].is_string(), "{}", ans.body);
}

#[test]
fn a_null_guard_on_a_form_field_does_not_type_it_as_null() {
    let wf: Workflow = serde_json::from_value(json!({
        "name": "signup", "version": "1.0.0",
        "trigger": { "http": { "method": "POST", "path": "/signup",
            "errors": { "missing_email": 422 } } },
        "steps": [
            { "fail": "missing_email", "field": "email",
              "if": "${request.body.email} == null" },
            { "name": "check", "node": "validate/email@1",
              "inputs": { "email": "${request.body.email}" } }
        ],
        "response": { "redirect": "/" }
    }))
    .unwrap();
    let built = EngineBuilder::new()
        .workflow("workflows/signup@1", wf)
        .build();
    assert!(built.is_ok(), "{:?}", built.err());
}

#[tokio::test]
async fn the_error_page_gets_the_shared_props_too() {
    let share = BTreeMap::from([
        ("app".to_owned(), "${env.BLOK_PUBLIC_APP}".to_owned()),
        ("path".to_owned(), "${request.headers.x-path}".to_owned()),
        ("user".to_owned(), "${auth.subject}".to_owned()),
    ]);
    let env = serde_json::Map::from_iter([("BLOK_PUBLIC_APP".to_owned(), json!("Loja"))]);
    let setup = Inertia::default()
        .with_error_page(Some("Errors/Show".to_owned()))
        .unwrap()
        .with_share(share, env);
    let page = failing("GET", &json!({ "page": "Orders/Show" }));
    let sent = [("x-inertia", "true"), ("x-path", "/orders/7")];
    let ans = call(&page, &request("GET", &sent, "gone"), Some(setup.clone())).await;
    assert_eq!(ans.status, 404);
    let props = &ans.body["props"];
    assert_eq!(
        (&props["app"], &props["path"]),
        (&json!("Loja"), &json!("/orders/7"))
    );
    assert!(props.get("user").is_none(), "no one is signed in: {props}");
    assert_eq!(ans.body["sharedProps"], json!(["app", "path"]));
    // A path no route serves renders the same page with 404.
    let req = request("GET", &[("x-inertia", "true")], "");
    let ans = blok_http::inertia::not_found(&setup, &req, "/nope", &blok_engine::NoopLogger)
        .await
        .unwrap();
    assert_eq!(
        (
            ans.status,
            &ans.body["component"],
            &ans.body["props"]["app"]
        ),
        (404, &json!("Errors/Show"), &json!("Loja"))
    );
    assert!(
        blok_http::inertia::not_found(&Inertia::default(), &req, "/", &blok_engine::NoopLogger)
            .await
            .is_none()
    );
}

#[tokio::test]
async fn a_deferred_prop_that_fails_is_rescued_and_the_page_stays() {
    let page = route_of(json!({
        "name": "orders-show", "version": "1.0.0",
        "trigger": { "http": { "method": "GET", "path": "/orders/:id",
            "errors": { "stats_down": 503 } } },
        "steps": [
            { "fail": "stats_down", "if": "${request.wants.stats} == true" },
            { "name": "props", "node": "data/map@1", "inputs": { "ok": true } }
        ],
        "result": "${props}",
        "response": { "page": "Orders/Show", "props": { "deferred": { "default": ["stats"] } } }
    }));
    let setup = || Some(Inertia::default());
    let full = call(
        &page,
        &request("GET", &[("x-inertia", "true")], ""),
        setup(),
    )
    .await;
    assert_eq!(full.status, 200, "{}", full.body);
    let reload = [
        ("x-inertia", "true"),
        ("x-inertia-partial-component", "Orders/Show"),
        ("x-inertia-partial-data", "stats"),
    ];
    let ans = call(&page, &request("GET", &reload, ""), setup()).await;
    assert_eq!(ans.status, 200, "{}", ans.body);
    assert_eq!(ans.body["rescuedProps"], json!(["stats"]));
    assert_eq!(ans.body["props"], json!({ "errors": {} }));
    // A reload that also asks for a prop the page always has still fails.
    let mixed = [
        ("x-inertia", "true"),
        ("x-inertia-partial-component", "Orders/Show"),
        ("x-inertia-partial-data", "stats,ok"),
    ];
    let ans = call(&page, &request("GET", &mixed, ""), setup()).await;
    assert_eq!(ans.status, 503, "{}", ans.body);
}

#[tokio::test]
async fn history_is_encrypted_by_the_app_and_cleared_after_a_logout() {
    let encrypted = || {
        Inertia::default()
            .with_secret(b"s3cret")
            .with_encrypt_history(true)
    };
    let inertia = request("GET", &[("x-inertia", "true")], "");
    let ans = call(&page_route(), &inertia, Some(encrypted())).await;
    assert_eq!(ans.body["encryptHistory"], true);
    assert!(ans.body.get("clearHistory").is_none(), "{}", ans.body);
    let public = route(
        "GET",
        &json!({ "page": "Orders/Show", "encryptHistory": false }),
    );
    let ans = call(&public, &inertia, Some(encrypted())).await;
    assert!(
        ans.body.get("encryptHistory").is_none(),
        "the route wins: {}",
        ans.body
    );
    // A logout clears the history on the page it sends the browser to.
    let logout = route("POST", &json!({ "redirect": "/", "clearHistory": true }));
    let ans = call(&logout, &request("POST", &[], ""), Some(encrypted())).await;
    let next = request(
        "GET",
        &[("x-inertia", "true"), ("cookie", &set_cookie(&ans))],
        "",
    );
    let ans = call(&page_route(), &next, Some(encrypted())).await;
    assert_eq!(ans.body["clearHistory"], true);
    let here = route(
        "GET",
        &json!({ "page": "Orders/Show", "clearHistory": true }),
    );
    let ans = call(&here, &inertia, None).await;
    assert_eq!(ans.body["clearHistory"], true);
}

fn signup_form() -> Route {
    route_of(json!({
        "name": "orders-show", "version": "1.0.0",
        "trigger": { "http": { "method": "POST", "path": "/orders/:id", "body": {
            "type": "object",
            "required": ["email", "name"],
            "properties": {
                "email": { "type": "string", "pattern": "^[^@ ]+@[^@ ]+$" },
                "name": { "type": "string", "minLength": 1 },
                "age": { "type": "integer", "minimum": 18 }
            }
        } } },
        "steps": [{ "name": "props", "node": "data/map@1",
            "inputs": { "age": "${request.body.age}" } }],
        "result": "${props}",
        "response": { "redirect": "/orders/7" }
    }))
}

#[tokio::test]
async fn a_body_schema_refuses_a_form_with_an_error_under_each_field() {
    let form = ("content-type", "application/x-www-form-urlencoded");
    let mut req = request("POST", &[form], "");
    req.body = json!({ "email": "nope", "name": "", "age": "16" });
    let ans = call(&signup_form(), &req, None).await;
    assert_eq!(
        (ans.status, &ans.body["error"]),
        (422, &json!("invalid_request"))
    );
    assert_eq!(
        ans.body["fields"],
        json!({
            "age": "The age field must be >= 18.",
            "email": "The email field must match pattern ^[^@ ]+@[^@ ]+$.",
            "name": "The name field is required."
        })
    );
    // An Inertia form goes back with them.
    let setup = Inertia::default().with_secret(b"s3cret");
    let mut req = request("POST", &[("x-inertia", "true"), ("referer", "/signup")], "");
    req.body = json!({ "email": "a@b.co" });
    let ans = call(&signup_form(), &req, Some(setup.clone())).await;
    assert_eq!(
        (ans.status, header(&ans, "location")),
        (302, Some("/signup"))
    );
    let next = request(
        "GET",
        &[("x-inertia", "true"), ("cookie", &set_cookie(&ans))],
        "",
    );
    let ans = call(&page_route(), &next, Some(setup)).await;
    assert_eq!(
        ans.body["props"]["errors"],
        json!({ "name": "The name field is required." })
    );
    // Form text is typed, and an empty input for a number is left out.
    let mut req = request("POST", &[form], "");
    req.body = json!({ "email": "a@b.co", "name": "Ana", "age": "" });
    let ans = call(&signup_form(), &req, None).await;
    assert_eq!(ans.status, 302, "{}", ans.body);
    let mut req = request("POST", &[form], "");
    req.body = json!({ "email": "a@b.co", "name": "Ana", "age": "20" });
    let ans = call(&signup_form(), &req, None).await;
    assert_eq!(ans.status, 302, "{}", ans.body);
}

#[tokio::test]
async fn precognition_checks_the_body_without_running_the_workflow() {
    let pre = |only: &str| {
        let mut headers = vec![("precognition", "true")];
        if !only.is_empty() {
            headers.push(("precognition-validate-only", only));
        }
        let mut req = request("POST", &headers, "");
        req.body = json!({ "email": "nope" });
        req
    };
    let ans = call(&signup_form(), &pre(""), None).await;
    assert_eq!(ans.status, 422);
    assert_eq!(header(&ans, "precognition"), Some("true"));
    assert_eq!(header(&ans, "vary"), Some("Precognition"));
    assert_eq!(
        ans.body["errors"],
        json!({
            "email": "The email field must match pattern ^[^@ ]+@[^@ ]+$.",
            "name": "The name field is required."
        })
    );
    let ans = call(&signup_form(), &pre("name"), None).await;
    assert_eq!(
        ans.body["errors"],
        json!({ "name": "The name field is required." })
    );
    let mut ok = pre("");
    ok.body = json!({ "email": "a@b.co", "name": "Ana" });
    let ans = call(&signup_form(), &ok, None).await;
    assert_eq!(
        (
            ans.status,
            header(&ans, "precognition-success"),
            header(&ans, "location")
        ),
        (204, Some("true"), None),
        "the workflow (a redirect) never ran"
    );
}
