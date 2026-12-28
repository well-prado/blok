//! How long the files of `public/` are kept (BLOK-748): a year for a name with its content's hash,
//! checked on each use otherwise, and never an error.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use blok_engine::EngineBuilder;
use blok_server::{BlokServerBuilder, ServerConfig};
use tower::ServiceExt;

const YEAR: &str = "public, max-age=31536000, immutable";
const HASHED: &str = "/assets/index-B_4Xvezc.js";

struct Public(PathBuf);

impl Drop for Public {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn public(name: &str, files: &[(&str, &str)]) -> Public {
    let dir = std::env::temp_dir().join(format!("blok-cache-{name}-{}", std::process::id()));
    for (file, text) in files {
        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    Public(dir)
}

fn app(public: &Public, production: bool, pages: bool) -> Router {
    let (engine, _) = EngineBuilder::new().build().unwrap();
    let builder = BlokServerBuilder::new(Arc::new(engine), Vec::new(), BTreeMap::new())
        .config(ServerConfig {
            enable_studio: false,
            enforce_runtime_readiness: false,
            security_headers: production,
            ..ServerConfig::default()
        })
        .public_dir(public.0.clone());
    let builder = if pages {
        builder.inertia(blok_http::Inertia::default())
    } else {
        builder
    };
    builder.build().unwrap().into_router()
}

/// The status and `cache-control` of an answer, and its `etag`.
async fn ask(app: &Router, path: &str, sent: &[(&str, &str)]) -> ((u16, String), String) {
    let mut request = Request::get(path);
    for (name, value) in sent {
        request = request.header(*name, *value);
    }
    let request = request.body(Body::empty()).unwrap();
    let res = app.clone().oneshot(request).await.unwrap();
    let text = |name| {
        let value = res.headers().get(name).map(|v| v.to_str().unwrap());
        value.unwrap_or_default().to_owned()
    };
    let cache = text(header::CACHE_CONTROL);
    ((res.status().as_u16(), cache), text(header::ETAG))
}

fn is(status: StatusCode, cache: &str) -> (u16, String) {
    (status.as_u16(), cache.to_owned())
}

#[tokio::test]
async fn a_hashed_file_is_kept_for_a_year_whole_in_part_or_unchanged() {
    let dir = public("hashed", &[("assets/index-B_4Xvezc.js", "hello()")]);
    let app = app(&dir, true, false);
    let (whole, etag) = ask(&app, HASHED, &[]).await;
    assert_eq!(whole, is(StatusCode::OK, YEAR));
    let (same, _) = ask(&app, HASHED, &[("if-none-match", &etag)]).await;
    assert_eq!(same, is(StatusCode::NOT_MODIFIED, YEAR));
    let (part, _) = ask(&app, HASHED, &[("range", "bytes=0-1")]).await;
    assert_eq!(part, is(StatusCode::PARTIAL_CONTENT, YEAR));
}

#[tokio::test]
async fn an_expo_build_is_kept_wherever_its_files_are() {
    let code = "_expo/static/js/web/entry-60f8a7d9fb5a2879efcecd7d8e67199b.js";
    let font = "assets/fonts/Ionicons.b4eb097d35f44ed943676fd56f6bdc51.ttf";
    let icon = "icon-3l3v5riyuja8t.png";
    let dir = public("expo", &[(code, "x"), (font, "x"), (icon, "x")]);
    let app = app(&dir, true, false);
    for (file, expected) in [(code, YEAR), (font, YEAR), (icon, "no-cache")] {
        let (found, _) = ask(&app, &format!("/{file}"), &[]).await;
        assert_eq!(found, is(StatusCode::OK, expected), "{file}");
    }
    let gone = "/_expo/static/js/web/entry-00f8a7d9fb5a2879efcecd7d8e67199b.js";
    let (missing, _) = ask(&app, gone, &[("accept", "*/*")]).await;
    assert_eq!(missing, is(StatusCode::NOT_FOUND, "no-store"));
}

#[tokio::test]
async fn a_plain_name_is_checked_on_each_use() {
    let names = [
        "index.html",
        "favicon.ico",
        "robots.txt",
        "apple-touch-icon.png",
        "assets/my-component.js",
        "assets/user-Settings.js",
        "assets/hero-1280x720.png",
        "assets/photo-20260115.jpg",
        "img/hero-B_4Xvezc.png",
    ];
    let dir = public("plain", &names.map(|name| (name, "x")));
    let app = app(&dir, true, false);
    for name in names {
        let path = format!("/{name}");
        let (whole, etag) = ask(&app, &path, &[]).await;
        assert_eq!(whole, is(StatusCode::OK, "no-cache"), "{name}");
        let (same, _) = ask(&app, &path, &[("if-none-match", &etag)]).await;
        assert_eq!(same, is(StatusCode::NOT_MODIFIED, "no-cache"), "{name}");
    }
}

#[tokio::test]
async fn an_error_is_never_kept() {
    let files = [
        ("assets/index-B_4Xvezc.js", "hello()"),
        ("index.html", "home"),
    ];
    let dir = public("errors", &files);
    let gone = "/assets/gone-Bp90A-aQ.js";
    for pages in [false, true] {
        let app = app(&dir, true, pages);
        let (missing, _) = ask(&app, gone, &[("accept", "*/*")]).await;
        assert_eq!(missing, is(StatusCode::NOT_FOUND, "no-store"));
        let (past, _) = ask(&app, HASHED, &[("range", "bytes=99-")]).await;
        assert_eq!(past, is(StatusCode::RANGE_NOT_SATISFIABLE, "no-store"));
        // An address that is no build file's keeps the 404 it had.
        let (plain, _) = ask(&app, "/nope.js", &[("accept", "*/*")]).await;
        assert_eq!(plain, is(StatusCode::NOT_FOUND, ""));
    }
    // The app's page, answered at the address of a file that is gone, is still a page.
    let app = app(&dir, true, false);
    let (page, _) = ask(&app, gone, &[("accept", "text/html")]).await;
    assert_eq!(page, is(StatusCode::OK, "no-cache"));
}

#[tokio::test]
async fn the_build_manifest_decides_when_there_is_one() {
    let manifest = r#"{ "index.html": { "file": "assets/index-DxkqpwzR.js", "name": "index",
        "css": ["assets/index-abcDefgh.css"] } }"#;
    let files = [
        (".vite/manifest.json", manifest),
        ("assets/index-DxkqpwzR.js", "x"),
        ("assets/index-abcDefgh.css", "x"),
        ("assets/copied-B_4Xvezc.png", "x"),
        ("broken/.vite/manifest.json", "{"),
        ("broken/assets/index-B_4Xvezc.js", "x"),
    ];
    let dir = public("manifest", &files);
    let app = app(&dir, true, true);
    for (path, expected) in [
        ("/assets/index-DxkqpwzR.js", YEAR),
        ("/assets/index-abcDefgh.css", YEAR),
        ("/assets/copied-B_4Xvezc.png", "no-cache"),
        ("/broken/assets/index-B_4Xvezc.js", "no-cache"),
    ] {
        let (found, _) = ask(&app, path, &[]).await;
        assert_eq!(found, is(StatusCode::OK, expected), "{path}");
    }
}

#[tokio::test]
async fn dev_answers_as_before() {
    let dir = public("dev", &[("assets/user-Settings.js", "x"), ("a.txt", "x")]);
    let app = app(&dir, false, false);
    let (kept, _) = ask(&app, "/assets/user-Settings.js", &[]).await;
    assert_eq!(kept, is(StatusCode::OK, YEAR));
    let (plain, _) = ask(&app, "/a.txt", &[]).await;
    assert_eq!(plain, is(StatusCode::OK, "no-cache"));
    let (gone, _) = ask(&app, "/assets/gone-Bp90A-aQ.js", &[]).await;
    assert_eq!(gone, is(StatusCode::NOT_FOUND, ""));
}
