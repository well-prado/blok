#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use base64::engine::general_purpose::STANDARD;
use blok_engine::{MemorySecretStore, SqlGateway};
use blok_store_sql::SqlStore;
use serde_json::{Value, json};

use super::super::seal::Keyring;
use super::super::tests::{KEY, database, reader};
use super::*;

/// A provider on loopback, with refresh tokens good for one use when `rotates`.
struct Provider {
    url: String,
    /// Seconds an access token lasts.
    life: AtomicI64,
    rotates: AtomicBool,
    /// Answers 503 to everything.
    down: AtomicBool,
    /// The consent was withdrawn: no refresh token works.
    withdrawn: AtomicBool,
    /// Milliseconds before each answer.
    slow: AtomicI64,
    issued: AtomicUsize,
    good: Mutex<BTreeSet<String>>,
    /// The PKCE challenge of the sign-in under way.
    challenge: Mutex<Option<String>>,
    asked: Mutex<Vec<BTreeMap<String, String>>>,
}

impl Provider {
    async fn start() -> Arc<Self> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let provider = Arc::new(Self {
            url: format!("http://{}", listener.local_addr().unwrap()),
            life: AtomicI64::new(3_600),
            rotates: AtomicBool::new(true),
            down: AtomicBool::new(false),
            withdrawn: AtomicBool::new(false),
            slow: AtomicI64::new(0),
            issued: AtomicUsize::new(0),
            good: Mutex::default(),
            challenge: Mutex::default(),
            asked: Mutex::default(),
        });
        let app = Router::new()
            .route("/token", post(token))
            .with_state(Arc::clone(&provider));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        provider
    }

    fn asked(&self, grant: &str) -> usize {
        let asked = self.asked.lock().unwrap();
        asked
            .iter()
            .filter(|form| form["grant_type"] == grant)
            .count()
    }

    fn issue(&self, refresh: bool) -> Value {
        let n = self.issued.fetch_add(1, Ordering::SeqCst) + 1;
        let mut answer = json!({
            "access_token": format!("access-{n}"),
            "expires_in": self.life.load(Ordering::SeqCst),
            "scope": "mail.read",
        });
        if refresh {
            let token = format!("refresh-{n}");
            self.good.lock().unwrap().insert(token.clone());
            answer["refresh_token"] = json!(token);
        }
        answer
    }
}

async fn token(State(provider): State<Arc<Provider>>, body: String) -> (StatusCode, Json<Value>) {
    let form = query_of(&format!("http://form/?{body}"));
    provider.asked.lock().unwrap().push(form.clone());
    let slow = u64::try_from(provider.slow.load(Ordering::SeqCst)).unwrap();
    tokio::time::sleep(Duration::from_millis(slow)).await;
    if provider.down.load(Ordering::SeqCst) {
        return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({})));
    }
    let refuse = |code: &str| (StatusCode::BAD_REQUEST, Json(json!({ "error": code })));
    match form["grant_type"].as_str() {
        "authorization_code" => {
            let expected = provider.challenge.lock().unwrap().take();
            let given = form.get("code_verifier").map(|v| provider::challenge(v));
            if form["code"] != "good-code" || expected != given {
                return refuse("invalid_grant");
            }
            (StatusCode::OK, Json(provider.issue(true)))
        }
        "refresh_token" => {
            let known = if provider.rotates.load(Ordering::SeqCst) {
                provider.good.lock().unwrap().remove(&form["refresh_token"])
            } else {
                provider
                    .good
                    .lock()
                    .unwrap()
                    .contains(&form["refresh_token"])
            };
            if !known || provider.withdrawn.load(Ordering::SeqCst) {
                return refuse("invalid_grant");
            }
            let rotates = provider.rotates.load(Ordering::SeqCst);
            (StatusCode::OK, Json(provider.issue(rotates)))
        }
        _ => (StatusCode::OK, Json(provider.issue(false))),
    }
}

fn person(provider: &Provider) -> AccountConfig {
    serde_json::from_value(json!({
        "client": "mail-app",
        "authorizeUrl": format!("{}/authorize", provider.url),
        "tokenUrl": format!("{}/token", provider.url),
        "scopes": ["mail.read"],
    }))
    .unwrap()
}

/// One replica: its own caches on the shared database.
pub(super) fn replica(sql: &Arc<SqlStore>, config: &AccountConfig) -> Arc<Accounts> {
    let mut env = MemorySecretStore::new();
    let client = [("clientId", "app-1"), ("clientSecret", "app-secret")];
    env.insert(
        "mail-app",
        client.map(|(k, v)| (k.to_owned(), v.to_owned())).into(),
    );
    on(sql, config, env, Keyring::single(KEY))
}

fn on(
    sql: &Arc<SqlStore>,
    config: &AccountConfig,
    env: MemorySecretStore,
    keyring: Keyring,
) -> Arc<Accounts> {
    let db = DbStore::new(
        Arc::clone(sql) as Arc<dyn SqlGateway>,
        keyring,
        "replica-a".to_owned(),
    );
    let configs = BTreeMap::from([("mail".to_owned(), config.clone())]);
    // Ages at once: each step reads the row, as another process would after a `NOTIFY`.
    Arc::new(Accounts::new(configs, Arc::new(db), Arc::new(env), Duration::ZERO).unwrap())
}

pub(super) fn query_of(url: &str) -> BTreeMap<String, String> {
    let url = reqwest::Url::parse(url).unwrap();
    url.query_pairs().into_owned().collect()
}

/// Signs in at `provider` as a person would; gives the parameters the browser comes back with.
async fn sign_in(accounts: &Accounts, provider: &Provider) -> BTreeMap<String, String> {
    let begun = accounts
        .begin("mail", "https://app.example.com/", "ana", None)
        .await
        .unwrap();
    let Begun::Open { url, .. } = begun else {
        panic!("a person has to sign in");
    };
    let sent = query_of(&url);
    assert_eq!(
        sent["redirect_uri"],
        "https://app.example.com/.well-known/blok/oauth/callback"
    );
    assert_eq!(sent["code_challenge_method"], "S256");
    *provider.challenge.lock().unwrap() = Some(sent["code_challenge"].clone());
    BTreeMap::from([
        ("state".to_owned(), sent["state"].clone()),
        ("code".to_owned(), "good-code".to_owned()),
    ])
}

async fn connect(accounts: &Accounts, provider: &Provider) {
    let back = sign_in(accounts, provider).await;
    let ended = accounts.callback(&back).await.unwrap();
    assert_eq!(ended.result, Ok(()));
}

pub(super) async fn access(accounts: &Accounts) -> Result<String, BlokError> {
    let fields = accounts.resolve_for_step("mail", &reader("run_1")).await?;
    Ok(fields.unwrap()["accessToken"].clone())
}

/// Moves the account `ms` into the past, as if that much time had gone by.
pub(super) async fn age(sql: &Arc<SqlStore>, ms: i64) {
    let text = "UPDATE blok_accounts SET
        expires_at_ms = CASE WHEN expires_at_ms > 0 THEN expires_at_ms - $1 ELSE 0 END,
        refreshed_at_ms = refreshed_at_ms - $1,
        next_try_ms = CASE WHEN next_try_ms > 0 THEN next_try_ms - $1 ELSE 0 END";
    super::super::tests::exec(sql, text, vec![json!(ms)])
        .await
        .unwrap();
}

pub(super) async fn state(accounts: &Accounts) -> String {
    let status = accounts.status().await.unwrap();
    status[0]["state"].as_str().unwrap().to_owned()
}

const HOUR: i64 = 60 * 60 * 1_000;

#[tokio::test]
async fn a_person_connects_and_the_state_is_good_once() {
    let sql = database("acc-connect").await;
    let provider = Provider::start().await;
    let accounts = replica(&sql, &person(&provider));
    assert_eq!(state(&accounts).await, "not_connected");
    let err = access(&accounts).await.unwrap_err();
    assert_eq!(err.code, "account_not_connected");
    assert!(!err.retryable && err.message.contains("connection connect mail"));

    let back = sign_in(&accounts, &provider).await;
    let mut forged = back.clone();
    forged.insert("state".into(), "forged".into());
    assert!(accounts.callback(&forged).await.unwrap().result.is_err());
    let ended = accounts.callback(&back).await.unwrap();
    assert_eq!(
        (ended.name.as_deref(), ended.result),
        (Some("mail"), Ok(()))
    );
    assert_eq!(access(&accounts).await.unwrap(), "access-1");
    let again = accounts.callback(&back).await.unwrap();
    assert!(again.name.is_none() && again.result.is_err());
    assert_eq!(provider.asked("authorization_code"), 1);
    assert_eq!(state(&accounts).await, "ok");
    let row = &accounts.status().await.unwrap()[0];
    assert_eq!(
        (&row["connectedBy"], &row["missingScopes"]),
        (&json!("ana"), &json!([]))
    );
}

#[tokio::test]
async fn a_refused_consent_tells_the_person_and_connects_nothing() {
    let sql = database("acc-denied").await;
    let provider = Provider::start().await;
    let accounts = replica(&sql, &person(&provider));
    let mut back = sign_in(&accounts, &provider).await;
    back.remove("code");
    back.insert("error".into(), "access_denied".into());
    let said = accounts.callback(&back).await.unwrap().result.unwrap_err();
    assert!(said.contains("access_denied"), "{said}");
    assert_eq!(state(&accounts).await, "not_connected");
    assert_eq!(provider.asked("authorization_code"), 0);
}

#[tokio::test]
async fn a_day_of_work_never_meets_an_ended_token() {
    for rotates in [true, false] {
        let sql = database(&format!("acc-day-{rotates}")).await;
        let provider = Provider::start().await;
        provider.rotates.store(rotates, Ordering::SeqCst);
        let accounts = replica(&sql, &person(&provider));
        connect(&accounts, &provider).await;
        let mut seen = BTreeSet::new();
        // A step every ten minutes for a day, on tokens that last an hour.
        for _ in 0..144 {
            seen.insert(access(&accounts).await.unwrap());
            let row = accounts.rows.load("mail").await.unwrap().unwrap();
            assert!(row.expires_at_ms > now_ms() + 4 * 60 * 1_000);
            age(&sql, 10 * 60 * 1_000).await;
        }
        let renewed = provider.asked("refresh_token");
        assert!((23..=26).contains(&renewed), "{renewed} renewals");
        assert_eq!(seen.len(), renewed + 1);
        assert_eq!(state(&accounts).await, "ok");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn replicas_renewing_at_once_ask_the_provider_once() {
    let sql = database("acc-race").await;
    let provider = Provider::start().await;
    let config = person(&provider);
    let replicas: Vec<_> = (0..4).map(|_| replica(&sql, &config)).collect();
    connect(&replicas[0], &provider).await;
    provider.slow.store(300, Ordering::SeqCst);
    for round in 1..=3 {
        // Past its end: nobody may go on with the old token.
        age(&sql, 2 * HOUR).await;
        let steps = replicas.iter().cycle().take(24).map(|accounts| {
            let accounts = Arc::clone(accounts);
            tokio::spawn(async move { access(&accounts).await })
        });
        let mut got = BTreeSet::new();
        for step in steps.collect::<Vec<_>>() {
            got.insert(step.await.unwrap().unwrap());
        }
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(provider.asked("refresh_token"), round);
    }
    assert_eq!(state(&replicas[3]).await, "ok");
}

#[tokio::test]
async fn a_withdrawn_consent_is_a_state_and_not_a_loop() {
    let sql = database("acc-gone").await;
    let provider = Provider::start().await;
    let accounts = replica(&sql, &person(&provider));
    connect(&accounts, &provider).await;
    provider.withdrawn.store(true, Ordering::SeqCst);
    age(&sql, 2 * HOUR).await;
    for _ in 0..20 {
        let err = access(&accounts).await.unwrap_err();
        assert_eq!(err.code, "account_needs_reconnect");
        assert!(!err.retryable);
    }
    accounts.upkeep().await.unwrap();
    assert_eq!(
        provider.asked("refresh_token"),
        1,
        "asked once, never again"
    );
    assert_eq!(state(&accounts).await, "reconnect");
    provider.withdrawn.store(false, Ordering::SeqCst);
    connect(&accounts, &provider).await;
    assert_eq!(state(&accounts).await, "ok");
    assert!(access(&accounts).await.is_ok());
}

#[tokio::test]
async fn an_outage_keeps_a_token_that_still_works_and_waits_longer_each_time() {
    let sql = database("acc-outage").await;
    let provider = Provider::start().await;
    let accounts = replica(&sql, &person(&provider));
    connect(&accounts, &provider).await;
    provider.down.store(true, Ordering::SeqCst);
    // Two minutes before its end: due, and still good.
    age(&sql, 58 * 60 * 1_000).await;
    for _ in 0..10 {
        assert_eq!(access(&accounts).await.unwrap(), "access-1");
    }
    assert_eq!(provider.asked("refresh_token"), 1);
    assert_eq!(state(&accounts).await, "failing");
    age(&sql, HOUR).await;
    let mut waits = Vec::new();
    for _ in 0..4 {
        let err = access(&accounts).await.unwrap_err();
        assert_eq!(
            (err.code.as_str(), err.retryable),
            ("account_unavailable", true)
        );
        waits.push(err.retry_after_ms().unwrap());
        age(&sql, HOUR).await;
    }
    assert!(waits.windows(2).all(|w| w[1] > w[0]), "{waits:?}");
    provider.down.store(false, Ordering::SeqCst);
    assert_eq!(access(&accounts).await.unwrap(), "access-2");
    assert_eq!(state(&accounts).await, "ok");
}

#[tokio::test]
async fn a_service_that_refuses_the_token_has_it_renewed_at_most_once_a_minute() {
    let sql = database("acc-refused").await;
    let provider = Provider::start().await;
    let accounts = replica(&sql, &person(&provider));
    connect(&accounts, &provider).await;
    // A token seconds old: the service's refusal says nothing about it.
    accounts.refused("mail", &reader("r")).await;
    assert_eq!(provider.asked("refresh_token"), 0);
    age(&sql, 5 * 60 * 1_000).await;
    for _ in 0..5 {
        accounts.refused("mail", &reader("r")).await;
    }
    assert_eq!(provider.asked("refresh_token"), 1);
    assert_eq!(access(&accounts).await.unwrap(), "access-2");
    provider.withdrawn.store(true, Ordering::SeqCst);
    age(&sql, 5 * 60 * 1_000).await;
    accounts.refused("mail", &reader("r")).await;
    assert_eq!(
        state(&accounts).await,
        "reconnect",
        "seen before the token ends"
    );
}

#[tokio::test]
async fn an_app_gets_its_own_token_with_no_person() {
    let sql = database("acc-machine").await;
    let provider = Provider::start().await;
    let config = AccountConfig {
        grant: config::AccountGrant::ClientCredentials,
        authorize_url: None,
        ..person(&provider)
    };
    let accounts = replica(&sql, &config);
    assert_eq!(access(&accounts).await.unwrap(), "access-1");
    assert_eq!(access(&accounts).await.unwrap(), "access-1");
    age(&sql, HOUR).await;
    assert_eq!(access(&accounts).await.unwrap(), "access-2");
    let begun = accounts.begin("mail", "", "ana", None).await.unwrap();
    assert_eq!(begun, Begun::Connected);
    assert_eq!(provider.asked("client_credentials"), 3);
    let asked = provider.asked.lock().unwrap();
    assert_eq!(asked[0]["client_secret"], "app-secret");
}

/// An RSA key made for this run, as a service account's JSON file has it.
fn rsa_key() -> String {
    let made = std::process::Command::new("openssl")
        .args([
            "genpkey",
            "-algorithm",
            "RSA",
            "-pkeyopt",
            "rsa_keygen_bits:2048",
        ])
        .output()
        .expect("openssl makes the test's RSA key");
    String::from_utf8(made.stdout).unwrap()
}

#[tokio::test]
async fn a_service_account_signs_its_own_request() {
    let sql = database("acc-service").await;
    let provider = Provider::start().await;
    let config = AccountConfig {
        grant: config::AccountGrant::JwtBearer,
        authorize_url: None,
        client: "robot".into(),
        ..person(&provider)
    };
    let file = json!({
        "client_email": "robot@project.example", "private_key": rsa_key(), "private_key_id": "k1",
    });
    let mut env = MemorySecretStore::new();
    let fields = [
        ("serviceAccount", file.to_string()),
        ("subject", "ana@acme.example".to_owned()),
    ];
    env.insert("robot", fields.map(|(k, v)| (k.to_owned(), v)).into());
    let accounts = on(&sql, &config, env, Keyring::single(KEY));
    assert_eq!(access(&accounts).await.unwrap(), "access-1");

    let asked = provider.asked.lock().unwrap()[0].clone();
    assert_eq!(
        asked["grant_type"],
        "urn:ietf:params:oauth:grant-type:jwt-bearer"
    );
    let parts: Vec<&str> = asked["assertion"].split('.').collect();
    let read =
        |part: &str| -> Value { serde_json::from_slice(&B64_URL.decode(part).unwrap()).unwrap() };
    assert_eq!(read(parts[0])["kid"], "k1");
    let claims = read(parts[1]);
    assert_eq!(claims["iss"], "robot@project.example");
    assert_eq!(claims["sub"], "ana@acme.example");
    assert_eq!(claims["scope"], "mail.read");
    assert_eq!(claims["aud"], format!("{}/token", provider.url));
}

#[tokio::test]
async fn new_settings_reach_an_app_token_without_anybody_connecting() {
    let sql = database("acc-settings").await;
    let provider = Provider::start().await;
    let mut config = AccountConfig {
        grant: config::AccountGrant::ClientCredentials,
        authorize_url: None,
        ..person(&provider)
    };
    access(&replica(&sql, &config)).await.unwrap();
    config.scopes.push("mail.send".into());
    let newer = replica(&sql, &config);
    // While both versions of the app run they do not fight over the row.
    assert_eq!(access(&newer).await.unwrap(), "access-1");
    age(&sql, 6 * 60 * 1_000).await;
    assert_eq!(access(&newer).await.unwrap(), "access-2");
    assert_eq!(
        provider.asked.lock().unwrap()[1]["scope"],
        "mail.read mail.send"
    );
}

/// Every text of the account tables and their logs.
async fn everything_stored(accounts: &Accounts) -> String {
    let mut out = String::new();
    for table in [
        "blok_accounts",
        "blok_account_logins",
        "blok_secret_reads",
        "blok_secret_audit",
    ] {
        let sql = format!("SELECT * FROM {table}");
        let rows = accounts.db().query(&sql, vec![]).await.unwrap();
        out.push_str(&json!(rows).to_string());
    }
    out
}

#[tokio::test]
async fn no_token_and_no_secret_is_readable_in_the_database_or_the_status() {
    let sql = database("acc-sealed").await;
    let provider = Provider::start().await;
    let accounts = replica(&sql, &person(&provider));
    let back = sign_in(&accounts, &provider).await;
    let stored = everything_stored(&accounts).await;
    assert!(!stored.contains(&back["state"]), "only the state's hash");
    accounts.callback(&back).await.unwrap();
    age(&sql, HOUR).await;
    access(&accounts).await.unwrap();
    provider.withdrawn.store(true, Ordering::SeqCst);
    age(&sql, 2 * HOUR).await;
    let told = access(&accounts).await.unwrap_err();
    let shown = json!(accounts.status().await.unwrap()).to_string();
    let stored = everything_stored(&accounts).await;
    assert!(stored.contains("run_1"), "who used it is logged");
    for text in [stored, shown, told.message, format!("{accounts:?}")] {
        for secret in ["access-", "refresh-", "app-secret", "good-code"] {
            assert!(!text.contains(secret), "{secret} in {text}");
        }
    }
    let fields = accounts.rows.load("mail").await.unwrap().unwrap();
    let tokens = accounts.rows.open(&fields).unwrap();
    assert!(!tokens.fields.values().any(|v| v.starts_with("refresh-")));
}

#[tokio::test]
async fn disconnecting_wipes_the_tokens_and_a_changed_key_is_moved_to() {
    let sql = database("acc-rekey").await;
    let provider = Provider::start().await;
    let config = person(&provider);
    let accounts = replica(&sql, &config);
    connect(&accounts, &provider).await;

    let new = STANDARD.encode([17_u8; 32]);
    let old = STANDARD.encode(KEY);
    let ring = |previous: Option<&str>| {
        let previous = previous.map(str::to_owned);
        let new = new.clone();
        Keyring::from_env(&move |name: &str| match name {
            "BLOK_SECRETS_KEY" => Some(new.clone()),
            "BLOK_SECRETS_PREVIOUS_KEYS" => previous.clone(),
            _ => None,
        })
        .unwrap()
    };
    let lost = on(&sql, &config, MemorySecretStore::new(), ring(None));
    let err = access(&lost).await.unwrap_err();
    assert_eq!(err.code, "secrets_key", "{}", err.message);
    let moving = on(&sql, &config, MemorySecretStore::new(), ring(Some(&old)));
    assert_eq!(access(&moving).await.unwrap(), "access-1");
    assert_eq!(moving.rekey().await.unwrap(), ["mail"]);
    assert_eq!(access(&lost).await.unwrap(), "access-1");

    lost.disconnect("mail", "ana").await.unwrap();
    assert_eq!(state(&lost).await, "not_connected");
    let err = access(&lost).await.unwrap_err();
    assert_eq!(err.code, "account_not_connected");
    let row = lost.rows.load("mail").await.unwrap().unwrap();
    assert!(row.sealed.is_none());
}

#[tokio::test]
async fn an_account_nobody_uses_is_kept_alive() {
    let sql = database("acc-idle").await;
    let provider = Provider::start().await;
    let accounts = replica(&sql, &person(&provider));
    connect(&accounts, &provider).await;
    accounts.upkeep().await.unwrap();
    assert_eq!(provider.asked("refresh_token"), 0);
    age(&sql, 8 * 24 * HOUR).await;
    accounts.upkeep().await.unwrap();
    accounts.upkeep().await.unwrap();
    assert_eq!(provider.asked("refresh_token"), 1);
}

#[test]
fn a_return_path_stays_in_the_app() {
    assert!(own_path("/settings?x=1"));
    for bad in [
        "//evil.example",
        "/\\evil.example",
        "https://evil.example",
        "/a\nb",
    ] {
        assert!(!own_path(bad), "{bad}");
    }
}
