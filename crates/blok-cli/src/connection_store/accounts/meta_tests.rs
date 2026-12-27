//! A service with no refresh token, as Meta's: a short token traded for one that lasts, one that
//! renews itself, and a Page the person picks.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use blok_store_sql::SqlStore;
use serde_json::{Value, json};

use super::super::tests::database;
use super::tests::{access, age, query_of, replica, state};
use super::*;

const DAY: i64 = 24 * 60 * 60 * 1_000;

#[derive(Default)]
struct Meta {
    url: String,
    renewed: AtomicUsize,
    /// Every token was withdrawn.
    withdrawn: AtomicBool,
    pages: Mutex<Vec<Value>>,
}

type Shared = State<Arc<Meta>>;
type Given = Query<BTreeMap<String, String>>;

fn refusal() -> (StatusCode, Json<Value>) {
    let error = json!({ "message": "The session was invalidated", "type": "OAuthException", "code": 190, "fbtrace_id": "A" });
    (StatusCode::BAD_REQUEST, Json(json!({ "error": error })))
}

/// The documented answer of Instagram: the token alone in a list, with no end.
async fn code() -> Json<Value> {
    let token = json!({ "access_token": "short", "user_id": "178", "permissions": "basic" });
    Json(json!({ "data": [token] }))
}

async fn exchange(Query(q): Given) -> (StatusCode, Json<Value>) {
    let good = q["access_token"] == "short"
        && q["client_secret"] == "app-secret"
        && q["grant_type"] == "ig_exchange_token";
    if !good {
        return refusal();
    }
    let answer = json!({ "access_token": "long-0", "expires_in": 60 * DAY / 1_000 });
    (StatusCode::OK, Json(answer))
}

async fn renew(State(meta): Shared, Query(q): Given) -> (StatusCode, Json<Value>) {
    let n = meta.renewed.fetch_add(1, Ordering::SeqCst);
    if meta.withdrawn.load(Ordering::SeqCst) || q["access_token"] != format!("long-{n}") {
        return refusal();
    }
    let answer =
        json!({ "access_token": format!("long-{}", n + 1), "expires_in": 60 * DAY / 1_000 });
    (StatusCode::OK, Json(answer))
}

async fn pages(State(meta): Shared, headers: HeaderMap) -> (StatusCode, Json<Value>) {
    if headers["authorization"] != "Bearer long-0" {
        return refusal();
    }
    let pages = meta.pages.lock().unwrap().clone();
    (StatusCode::OK, Json(json!({ "data": pages, "paging": {} })))
}

async fn meta(names: &[&str]) -> Arc<Meta> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let page = |name: &&str| json!({ "id": format!("id-{name}"), "name": name, "access_token": format!("page-{name}") });
    // A Page the person may only look at comes with no token.
    let mut list = vec![json!({ "id": "9", "name": "Only a reader" })];
    list.extend(names.iter().map(page));
    let meta = Arc::new(Meta {
        url: format!("http://{}", listener.local_addr().unwrap()),
        pages: Mutex::new(list),
        ..Meta::default()
    });
    let app = Router::new()
        .route("/token", post(code))
        .route("/exchange", get(exchange))
        .route("/renew", get(renew))
        .route("/accounts", get(pages))
        .with_state(Arc::clone(&meta));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    meta
}

fn instagram(meta: &Meta) -> Value {
    let url = &meta.url;
    json!({
        "client": "mail-app",
        "authorizeUrl": format!("{url}/authorize"),
        "tokenUrl": format!("{url}/token"),
        "scopes": ["basic", "publish"],
        "scopeSeparator": ",",
        "pkce": false,
        "fields": { "accessToken": "access_token", "userId": "user_id" },
        "values": { "apiBase": "https://graph.instagram.com/v27.0" },
        "exchange": { "url": format!("{url}/exchange"), "params": {
            "grant_type": "ig_exchange_token", "client_secret": "{clientSecret}", "access_token": "{accessToken}",
        } },
        "renew": { "url": format!("{url}/renew"), "params": {
            "grant_type": "ig_refresh_token", "access_token": "{accessToken}",
        } },
    })
}

fn facebook(meta: &Meta) -> Value {
    let mut account = instagram(meta);
    let own = account.as_object_mut().unwrap();
    own.remove("renew");
    own.remove("values");
    own.insert(
        "fields".into(),
        json!({ "accessToken": "chosen.access_token", "pageId": "chosen.id" }),
    );
    let choose =
        json!({ "url": format!("{}/accounts", meta.url), "items": "data", "label": "name" });
    own.insert("choose".into(), choose);
    account
}

fn on(sql: &Arc<SqlStore>, account: Value) -> Arc<Accounts> {
    let config: AccountConfig = serde_json::from_value(account).unwrap();
    assert_eq!(config.problems("mail"), Vec::<String>::new());
    replica(sql, &config)
}

/// Signs in, up to what the callback answers, and how the terminal's ticket stands.
async fn sign_in(accounts: &Accounts) -> (Returned, String) {
    let begun = accounts
        .begin("mail", "https://app.example.com", "ana", Some("/after"))
        .await
        .unwrap();
    let Begun::Open { url, ticket } = begun else {
        panic!("a person has to sign in");
    };
    let state = query_of(&url)["state"].clone();
    let back = BTreeMap::from([("state".into(), state), ("code".into(), "c".into())]);
    (accounts.callback(&back).await.unwrap(), ticket)
}

async fn pick(accounts: &Accounts, state: &str, choice: &str) -> Returned {
    let query = BTreeMap::from([
        ("state".into(), state.to_owned()),
        ("choice".into(), choice.to_owned()),
    ]);
    accounts.callback(&query).await.unwrap()
}

async fn fields(accounts: &Accounts) -> Fields {
    let reader = super::super::tests::reader("run_1");
    let found = accounts.resolve_for_step("mail", &reader).await.unwrap();
    found.unwrap()
}

#[tokio::test]
async fn a_token_that_renews_itself_lasts_a_year_and_not_past_its_end() {
    let sql = database("acc-ig").await;
    let meta = meta(&[]).await;
    let accounts = on(&sql, instagram(&meta));
    assert_eq!(sign_in(&accounts).await.0.result, Ok(()));
    let given = fields(&accounts).await;
    assert_eq!(given["accessToken"], "long-0", "the short one is not kept");
    assert_eq!(given["userId"], "178", "said only with the code");
    assert_eq!(given["apiBase"], "https://graph.instagram.com/v27.0");
    let status = &accounts.status().await.unwrap()[0];
    assert_eq!(status["missingScopes"], json!(["publish"]));

    // A step a week for a year, on tokens of 60 days.
    for _ in 0..52 {
        assert!(access(&accounts).await.unwrap().starts_with("long-"));
        assert_eq!(state(&accounts).await, "ok");
        age(&sql, 7 * DAY).await;
    }
    let renewed = meta.renewed.load(Ordering::SeqCst);
    assert!((9..=13).contains(&renewed), "{renewed} renewals");
    assert_eq!(fields(&accounts).await["userId"], "178");

    // Nobody used it for 61 days: asking with an ended token is of no use.
    age(&sql, 61 * DAY).await;
    let asked = meta.renewed.load(Ordering::SeqCst);
    for _ in 0..3 {
        let err = access(&accounts).await.unwrap_err();
        assert_eq!(err.code, "account_needs_reconnect");
    }
    assert_eq!(meta.renewed.load(Ordering::SeqCst), asked);
}

#[tokio::test]
async fn a_withdrawn_token_that_renews_itself_shows_at_once() {
    let sql = database("acc-ig-gone").await;
    let meta = meta(&[]).await;
    let accounts = on(&sql, instagram(&meta));
    sign_in(&accounts).await;
    age(&sql, 2 * DAY).await;
    meta.withdrawn.store(true, Ordering::SeqCst);
    let reader = super::super::tests::reader("run_1");
    accounts.refused("mail", &reader).await;
    assert_eq!(state(&accounts).await, "reconnect");
}

#[tokio::test]
async fn one_page_is_taken_and_none_is_told() {
    let sql = database("acc-fb-one").await;
    let meta = meta(&["Bakery"]).await;
    let accounts = on(&sql, facebook(&meta));
    let (ended, ticket) = sign_in(&accounts).await;
    assert_eq!((&ended.result, &ended.choose), (&Ok(()), &None));
    assert_eq!(accounts.outcome(&ticket).await.unwrap(), Some(Ok(())));
    let given = fields(&accounts).await;
    assert_eq!(given["accessToken"], "page-Bakery");
    assert_eq!(given["pageId"], "id-Bakery");
    // A Page's token has no end, whatever the person's had.
    let row = &accounts.status().await.unwrap()[0];
    assert_eq!(
        (&row["account"], &row["state"]),
        (&json!("Bakery"), &json!("ok"))
    );
    assert_eq!(row["expiresAtMs"], Value::Null);
    age(&sql, 400 * DAY).await;
    assert_eq!(access(&accounts).await.unwrap(), "page-Bakery");

    meta.pages.lock().unwrap().truncate(1);
    let (ended, _) = sign_in(&accounts).await;
    assert!(ended.result.unwrap_err().contains("lists nothing"));
    assert_eq!(
        access(&accounts).await.unwrap(),
        "page-Bakery",
        "what was connected stays"
    );
}

#[tokio::test]
async fn only_the_items_that_fit_are_shown() {
    let sql = database("acc-only").await;
    let meta = meta(&["Bakery", "Shop"]).await;
    let mut account = facebook(&meta);
    account["choose"]["only"] = json!({ "name": "Shop" });
    let accounts = on(&sql, account);
    let (ended, _) = sign_in(&accounts).await;
    assert_eq!((&ended.result, &ended.choose), (&Ok(()), &None));
    assert_eq!(fields(&accounts).await["pageId"], "id-Shop");
}

#[tokio::test]
async fn several_pages_wait_for_the_person() {
    let sql = database("acc-fb-many").await;
    let meta = meta(&["Bakery", "Shop"]).await;
    let accounts = on(&sql, facebook(&meta));
    let (ended, ticket) = sign_in(&accounts).await;
    let choosing = ended.choose.unwrap();
    assert_eq!(choosing.options, ["Bakery", "Shop"]);
    assert_eq!(state(&accounts).await, "not_connected");
    assert_eq!(accounts.outcome(&ticket).await.unwrap(), None);

    let ended = pick(&accounts, &choosing.state, "1").await;
    assert_eq!((ended.result, ended.choose), (Ok(()), None));
    assert_eq!(ended.return_to.as_deref(), Some("/after"));
    assert_eq!(accounts.outcome(&ticket).await.unwrap(), Some(Ok(())));
    assert_eq!(access(&accounts).await.unwrap(), "page-Shop");
    let again = pick(&accounts, &choosing.state, "0").await;
    assert!(again.name.is_none() && again.result.is_err());
    assert_eq!(access(&accounts).await.unwrap(), "page-Shop");

    // A place that is not in the list connects nothing, and the terminal hears of it.
    let (ended, ticket) = sign_in(&accounts).await;
    let ended = pick(&accounts, &ended.choose.unwrap().state, "7").await;
    assert!(ended.result.is_err());
    assert!(matches!(
        accounts.outcome(&ticket).await.unwrap(),
        Some(Err(_))
    ));
}
