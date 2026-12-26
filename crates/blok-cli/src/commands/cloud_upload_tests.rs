use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::http::{Method, Uri};

use super::*;

const OWN: &str = "FROM debian:trixie-slim\n";
const COPY: &str = "FROM registry.example.com/mirror/debian:trixie-slim\n";

#[derive(Default)]
struct Seen {
    asked: Value,
    uploaded: Vec<u8>,
}

/// A panel stand-in whose upload slot answers `dockerfile`, and which takes the upload itself.
async fn panel(dockerfile: Option<&'static str>) -> (Api, Arc<Mutex<Seen>>) {
    let seen: Arc<Mutex<Seen>> = Arc::default();
    let log = Arc::clone(&seen);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let blob = format!("{base}/blob");
    let app = Router::new().fallback(move |method: Method, uri: Uri, body: Bytes| async move {
        let mut seen = log.lock().unwrap();
        if method == Method::PUT {
            seen.uploaded = body.to_vec();
            return axum::Json(Value::Null);
        }
        assert_eq!(uri.path(), "/v1/projects/prj_1/uploads");
        seen.asked = serde_json::from_slice(&body).unwrap();
        let mut slot = json!({ "upload_url": blob, "source_path": "source/x.tar.gz" });
        if let Some(text) = dockerfile {
            slot["dockerfile"] = json!(text);
        }
        axum::Json(slot)
    });
    tokio::spawn(async move { axum::serve(listener, app).await });
    (Api::for_tests(&base).unwrap(), seen)
}

/// Deploys a folder holding only `dockerfile`: what the panel was asked, and the unpacked upload.
async fn deployed(name: &str, dockerfile: &str, answer: Option<&'static str>) -> (Value, String) {
    let dir = std::env::temp_dir().join(format!("blok-cloud-upload-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("Dockerfile"), dockerfile).unwrap();
    let (mut api, seen) = panel(answer).await;
    let opts = ApiDeploy {
        app: "shop",
        plan: "hibernate",
        region: None,
        base_image: "blokctl:test",
        connections: None,
        env: &[],
        service: None,
        database: None,
        team: None,
    };
    let body = deploy_body(&dir, &mut api, "prj_1", &opts).await.unwrap();
    assert_eq!(body["source_path"], "source/x.tar.gz");
    let kept = std::fs::read_to_string(dir.join("Dockerfile")).unwrap();
    assert_eq!(kept, dockerfile, "the folder's own file stays as it is");
    std::fs::remove_dir_all(&dir).unwrap();
    let seen = seen.lock().unwrap();
    let mut tar = String::new();
    let mut gz = flate2::read::GzDecoder::new(&seen.uploaded[..]);
    std::io::Read::read_to_string(&mut gz, &mut tar).unwrap();
    (seen.asked.clone(), tar)
}

#[tokio::test]
async fn the_upload_takes_the_dockerfile_the_panel_answers() {
    let (asked, tar) = deployed("copies", OWN, Some(COPY)).await;
    assert_eq!(asked, json!({ "dockerfile": OWN }));
    assert!(tar.contains(COPY) && !tar.contains(OWN));
}

#[tokio::test]
async fn a_panel_without_copies_gets_the_dockerfile_as_it_is() {
    let (_, tar) = deployed("none", OWN, None).await;
    assert!(tar.contains(OWN));
}

#[tokio::test]
async fn a_dockerfile_too_long_for_the_panel_is_not_sent_along() {
    let long = format!("{OWN}{}", "#\n".repeat(MAX_DOCKERFILE / 2));
    let (asked, tar) = deployed("long", &long, None).await;
    assert_eq!(asked, json!({}));
    assert!(tar.contains(OWN));
}
