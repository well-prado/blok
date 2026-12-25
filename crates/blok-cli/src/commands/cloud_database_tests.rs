use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::http::{Method, StatusCode, Uri};
use axum::response::IntoResponse as _;

use super::*;

type Seen = Arc<Mutex<Vec<(String, Value)>>>;

fn everything() -> Value {
    json!({
        "team_id": "t1", "can_connect": true, "shared": false,
        "managed_offer": { "cu_hour_usd": 0.25, "gb_month_usd": 0.5, "cap": null },
        "accounts": [
            { "id": "int_1", "kind": "neon", "name": "Acme", "org_id": null },
            { "id": "int_2", "kind": "neon", "name": "Home", "org_id": null },
            { "id": "int_3", "kind": "prisma", "name": "Acme", "org_id": null }
        ]
    })
}

/// A panel stand-in: `connect_status` is what `POST /v1/projects/:id/database` answers.
async fn panel(connect_status: StatusCode) -> (Api, Seen) {
    let seen: Seen = Arc::default();
    let log = Arc::clone(&seen);
    let app = Router::new().fallback(move |method: Method, uri: Uri, body: Bytes| async move {
        let parsed = serde_json::from_slice(&body).unwrap_or(Value::Null);
        log.lock()
            .unwrap()
            .push((format!("{method} {uri}"), parsed));
        let (status, answer) = match uri.path() {
            "/v1/database-options" => (StatusCode::OK, everything()),
            "/v1/keys/cli" => (
                StatusCode::OK,
                json!({ "kid": "kid1", "jwk": {
                    "x": "axfR8uEsQkf4vOblY6RA8ncDfYEt6zOg9KE5RdiYwpY",
                    "y": "T-NC4v4af5uO5-tKfA-eFivOM1drMV7Oy7ZAaDe_UfU"
                }}),
            ),
            _ if connect_status.is_success() => (connect_status, json!({})),
            _ => (
                connect_status,
                json!({ "error": "already_connected", "message": "has one" }),
            ),
        };
        (status, axum::Json(answer)).into_response()
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    (Api::for_tests(&format!("http://{addr}")).unwrap(), seen)
}

fn choice(kind: DatabaseKind, account: Option<&str>, url: Option<&str>) -> DatabaseChoice {
    DatabaseChoice::new(Some(kind), account, url.map(ToOwned::to_owned))
        .unwrap()
        .unwrap()
}

fn refused() -> BlokError {
    BlokError::new("database_required", "none", NODE, ErrorCategory::Dependency)
}

#[tokio::test]
async fn a_missing_database_lists_every_option_with_its_flag() {
    let (mut api, seen) = panel(StatusCode::CREATED).await;
    let err = missing(&mut api, refused(), "notes", Some("us east&x")).await;
    assert_eq!(err.code, "database_required");
    assert!(err.message.contains("Nothing was created or uploaded"));
    let hint = err.extra.unwrap().remediation.unwrap();
    for line in [
        "--database managed: BLOK Postgres, on your BLOK Cloud bill (US$0.25 per compute hour, US$0.50 per GB a month)",
        "--database neon --database-account int_1: a new database in your neon account \"Acme\"",
        "--database neon --database-account int_2:",
        "--database prisma: a new",
        "--database external: a Postgres you already run, its URL in BLOK_CLOUD_DATABASE_URL",
    ] {
        assert!(hint.contains(line), "{line} is not in {hint}");
    }
    assert!(!hint.contains("/projects/new"), "{hint}");
    let asked = seen.lock().unwrap()[0].0.clone();
    assert_eq!(asked, "GET /v1/database-options?region=us+east%26x");
}

#[test]
fn no_account_points_at_the_panel_and_a_member_at_an_admin() {
    let none = json!({ "can_connect": true, "accounts": [], "managed_offer": null });
    let text = describe(&none, "https://panel.example.com");
    assert!(
        text.contains("https://panel.example.com/projects/new"),
        "{text}"
    );
    assert!(!text.contains("--database managed"), "{text}");
    let member = json!({ "can_connect": false, "accounts": [], "managed_offer": null });
    assert!(describe(&member, "x").contains("ask one of them"));
}

#[tokio::test]
async fn the_choice_is_connected_and_an_url_leaves_sealed() {
    let (mut api, seen) = panel(StatusCode::CREATED).await;
    let link = json!({ "project_id": "prj_1", "has_database": false });
    let neon = choice(
        DatabaseKind::Neon,
        Some("int_2"),
        Some("postgres://ignored"),
    );
    connect(&mut api, &link, &neon).await.unwrap();
    let own = choice(
        DatabaseKind::External,
        None,
        Some("postgres://u:hunter2@db/app"),
    );
    assert!(!format!("{own:?}").contains("hunter2"));
    connect(&mut api, &link, &own).await.unwrap();
    let calls = seen.lock().unwrap().clone();
    assert_eq!(calls[0].0, "POST /v1/projects/prj_1/database");
    assert_eq!(
        calls[0].1,
        json!({ "provider": "neon", "integration_id": "int_2" })
    );
    assert_eq!(calls[2].1["provider"], "external");
    assert!(
        calls[2].1["database_url"]
            .as_str()
            .unwrap()
            .starts_with("e2.kid1.")
    );
}

#[tokio::test]
async fn a_project_that_has_its_database_keeps_it() {
    let (mut api, seen) = panel(StatusCode::CONFLICT).await;
    let managed = choice(DatabaseKind::Managed, None, None);
    let has = json!({ "project_id": "prj_1", "has_database": true });
    connect(&mut api, &has, &managed).await.unwrap();
    assert!(seen.lock().unwrap().is_empty());
    // An older panel does not say, and refuses the second one.
    connect(&mut api, &json!({ "project_id": "prj_1" }), &managed)
        .await
        .unwrap();
}

#[test]
fn external_needs_its_url() {
    let err = DatabaseChoice::new(Some(DatabaseKind::External), None, Some(" ".to_owned()));
    assert!(err.unwrap_err().message.contains(URL_ENV));
    assert!(DatabaseChoice::new(None, None, None).unwrap().is_none());
}
