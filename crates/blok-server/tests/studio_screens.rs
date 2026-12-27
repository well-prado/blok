//! Studio's pages at `/__blok/studio` (BLOK-433): packed in the binary, with a link to any of them
//! working, and with nothing on them that asks for a sign-in before the page can.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::io::Write as _;
use std::sync::{Arc, OnceLock};

use axum::body::Body;
use axum::http::{Request, Response, StatusCode, header};
use blok_engine::EngineBuilder;
use blok_server::BlokServerBuilder;
use blok_server::studio_api::screens::{Packed, Screens};
use tower::ServiceExt;

const INDEX: &str = "<!doctype html><div id=\"root\"></div>";

fn gzip(text: &str) -> &'static [u8] {
    let mut out = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    out.write_all(text.as_bytes()).unwrap();
    Vec::leak(out.finish().unwrap())
}

fn packed() -> Packed {
    static FILES: OnceLock<Packed> = OnceLock::new();
    FILES.get_or_init(|| {
        Vec::leak(vec![
            ("assets/app-Bp90A-aQ.js", gzip("studio()")),
            ("index.html", gzip(INDEX)),
        ])
    })
}

async fn get(screens: Screens, path: &str, headers: &[(&str, &str)]) -> Response<Body> {
    let (engine, _) = EngineBuilder::new().build().unwrap();
    let app = BlokServerBuilder::new(Arc::new(engine), Vec::new(), BTreeMap::new())
        .studio_screens(screens)
        .build()
        .unwrap()
        .into_router();
    let mut request = Request::get(path);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    app.oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap()
}

async fn text(answer: Response<Body>) -> String {
    let bytes = axum::body::to_bytes(answer.into_body(), 1 << 20).await;
    String::from_utf8(bytes.unwrap().to_vec()).unwrap()
}

#[tokio::test]
async fn a_link_to_any_page_opens_studio() {
    let home = get(Screens::Packed(packed()), "/__blok", &[]).await;
    assert_eq!(home.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(home.headers()[header::LOCATION], "/__blok/studio");
    for page in [
        "/__blok/studio",
        "/__blok/studio/",
        "/__blok/studio/runs/run_1",
        "/__blok/studio/workflows/orders/create@1",
    ] {
        let answer = get(Screens::Packed(packed()), page, &[]).await;
        assert_eq!(answer.status(), StatusCode::OK, "{page}");
        let policy = answer.headers()[header::CONTENT_SECURITY_POLICY].to_str();
        assert!(policy.unwrap().contains("script-src 'self';"), "{page}");
        assert_eq!(text(answer).await, INDEX, "{page}");
    }
}

#[tokio::test]
async fn a_file_goes_as_it_is_packed_to_who_takes_gzip_and_only_once() {
    let path = "/__blok/studio/assets/app-Bp90A-aQ.js";
    let zipped = get(
        Screens::Packed(packed()),
        path,
        &[("accept-encoding", "br, gzip")],
    )
    .await;
    assert_eq!(zipped.headers()[header::CONTENT_ENCODING], "gzip");
    let kept = zipped.headers()[header::CACHE_CONTROL].to_str().unwrap();
    assert!(kept.contains("immutable"), "{kept}");
    let etag = zipped.headers()[header::ETAG].to_str().unwrap().to_owned();

    let plain = get(Screens::Packed(packed()), path, &[]).await;
    assert!(!plain.headers().contains_key(header::CONTENT_ENCODING));
    assert_eq!(text(plain).await, "studio()");

    let again = get(Screens::Packed(packed()), path, &[("if-none-match", &etag)]).await;
    assert_eq!(again.status(), StatusCode::NOT_MODIFIED);
}

#[tokio::test]
async fn a_file_that_is_not_there_is_not_the_page() {
    let missing = "/__blok/studio/assets/old-Bp90A-aQ.js";
    let answer = get(Screens::Packed(packed()), missing, &[]).await;
    assert_eq!(answer.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_build_without_the_screens_says_where_to_find_them() {
    let answer = get(Screens::default(), "/__blok/studio", &[]).await;
    assert_eq!(answer.status(), StatusCode::NOT_FOUND);
    assert!(text(answer).await.contains("without Studio's screens"));
}
