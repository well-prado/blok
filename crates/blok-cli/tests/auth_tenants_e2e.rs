//! `@blok/auth --with tenants` (BLOK-317): the same e-mail in two tenants is two accounts. A new
//! app passes its own checks, and an app that already has users opts in without losing one, on
//! `SQLite` and, when `BLOK_TEST_POSTGRES_URL` names a login that may CREATE DATABASE, on Postgres.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::{Path, PathBuf};

use blok_cli::{Cli, execute_cli};
use blok_domain::{BlokError, HostOs};
use blok_engine::{FakeBinaryProbe, SqlGateway, SqlStatement};
use blok_store_sql::SqlStore;
use clap::Parser;
use serde_json::{Value, json};

/// scrypt of `password-of-shop-a` (the block's own login test uses it too).
const HASH: &str = "scrypt$aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa$d82469554b70e97a46eb8e4b959c76b3cf849cd115c8b68dc65502a78d9ef3d4";
const PASSWORD: &str = "password-of-shop-a";

fn nanos() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos()
}

async fn cli(dir: &Path, args: &[&str]) -> Result<String, BlokError> {
    let mut full = vec!["blokctl"];
    full.extend_from_slice(args);
    let probe = FakeBinaryProbe::new(HostOs::Linux).with_binary("node", "22.12.0");
    Box::pin(execute_cli(Cli::parse_from(full), dir, &probe)).await
}

async fn ok(dir: &Path, args: &[&str]) -> String {
    cli(dir, args)
        .await
        .unwrap_or_else(|e| panic!("blokctl {}: [{}] {}", args.join(" "), e.code, e.message))
}

/// A new app with `@blok/auth` and its `features`, without the starter's route (it names no access
/// rule, which `tenants` asks of every route).
async fn app(label: &str, features: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("blok-tenants-e2e-{label}-{}", nanos()));
    std::fs::create_dir_all(&root).unwrap();
    ok(&root, &["init", "app", "--runtimes", "runtime.nodejs"]).await;
    let dir = root.join("app");
    std::fs::remove_dir_all(dir.join("workflows/v1/hello")).unwrap();
    let mut args = vec!["add", "block", "@blok/auth", "--db", "sql"];
    if !features.is_empty() {
        args.extend(["--with", features]);
    }
    ok(&dir, &args).await;
    dir
}

async fn add(dir: &Path, features: &str) -> Result<String, BlokError> {
    let args = [
        "add",
        "block",
        "@blok/auth",
        "--db",
        "sql",
        "--with",
        features,
    ];
    cli(dir, &args).await
}

/// A database an app was served on before it opted in.
struct Db {
    store: SqlStore,
    url: String,
}

impl Db {
    async fn open(url: String) -> Self {
        let store = SqlStore::connect(&url).await.unwrap();
        Self { store, url }
    }

    /// The database at `url`, else the app's own `SQLite`.
    async fn of(dir: &Path, url: Option<String>) -> Self {
        match url {
            Some(url) => Self::open(url).await,
            None => Self::sqlite(dir).await,
        }
    }

    async fn sqlite(dir: &Path) -> Self {
        let file = dir.join(".blok/dev.sqlite");
        Self::open(format!("sqlite://{}?mode=rwc", file.display())).await
    }

    async fn sql(&self, sql: &str) -> Result<Vec<Value>, BlokError> {
        let statement = SqlStatement {
            sql: sql.to_owned(),
            params: vec![],
            expect: None,
        };
        let results = self.store.run(&[statement]).await?;
        Ok(results
            .into_iter()
            .flat_map(|r| r.rows)
            .map(Value::Object)
            .collect())
    }

    async fn users(&self) -> Vec<Value> {
        let columns = "id, email, password_hash, created_at, tenant_id";
        self.sql(&format!(
            "SELECT {columns} FROM blok_auth_users ORDER BY id"
        ))
        .await
        .unwrap()
    }

    async fn add_user(&self, id: &str, email: &str) {
        self.sql(&format!("INSERT INTO blok_auth_users (id, email, password_hash, adapter, created_at) VALUES ('{id}', '{email}', '{HASH}', 'sql', '2026-01-01T00:00:00Z')"))
            .await
            .unwrap();
    }

    async fn add_user_of(&self, id: &str, email: &str, tenant: &str) -> Result<(), BlokError> {
        self.sql(&format!("INSERT INTO blok_auth_users (id, email, password_hash, adapter, created_at, tenant_id) VALUES ('{id}', '{email}', '{HASH}', 'sql', '2026-01-01T00:00:00Z', '{tenant}')"))
            .await
            .map(|_| ())
    }

    async fn signs_in(&self, dir: &Path, host: &str, email: &str, id: &str) {
        let session = self.login(dir, host, email).await.unwrap();
        assert_eq!(session["userId"], id, "{email} at {host}");
    }

    async fn login(&self, dir: &Path, host: &str, email: &str) -> Result<Value, BlokError> {
        let input = json!({
            "headers": { "host": host },
            "body": { "email": email, "password": PASSWORD },
        });
        let input = input.to_string();
        let workflow = "workflows/auth/login@1";
        let out = cli(
            dir,
            &["run", workflow, "--input", &input, "--db", &self.url],
        )
        .await?;
        Ok(serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out}")))
    }
}

fn user(id: &str, email: &str, tenant: &str) -> Value {
    json!({ "id": id, "email": email, "password_hash": HASH, "created_at": "2026-01-01T00:00:00Z", "tenant_id": tenant })
}

/// After the opt-in: the old users sign in at their site, and a new tenant takes an e-mail of theirs.
async fn a_new_tenant_is_apart_from_main(dir: &Path, db: &Db) {
    db.sql("INSERT INTO blok_auth_tenant_hosts (host, tenant_id) VALUES ('old.example', 'main'), ('new.example', 'new')")
        .await
        .unwrap();
    db.add_user_of("u3", "ana@example.com", "new")
        .await
        .unwrap();
    let twice = db.add_user_of("u4", "ana@example.com", "new").await;
    assert!(twice.is_err(), "one account per e-mail inside a tenant");
    for (host, email, id) in [
        ("old.example", "ana@example.com", "u1"),
        ("old.example", "bia@example.com", "u2"),
        ("new.example", "ana@example.com", "u3"),
    ] {
        db.signs_in(dir, host, email, id).await;
    }
    let crossed = db.login(dir, "new.example", "bia@example.com").await;
    assert_eq!(crossed.unwrap_err().code, "invalid_credentials");
    let nowhere = db.login(dir, "nobody.example", "ana@example.com").await;
    assert_eq!(nowhere.unwrap_err().code, "forbidden");
}

/// An app with users, an identity of a provider and a session opts in on `db`.
async fn an_app_with_users_opts_in(label: &str, db: Option<String>) {
    let dir = app(label, "code,oidc").await;
    let db = Db::of(&dir, db).await;
    ok(&dir, &["migrate", "up", "--db", &db.url]).await;
    db.add_user("u1", "ana@example.com").await;
    db.add_user("u2", "bia@example.com").await;
    db.sql("INSERT INTO blok_auth_identities (issuer, subject, user_id, email, created_at) VALUES ('https://idp.example', 's1', 'u1', 'ana@example.com', 1)")
        .await
        .unwrap();

    let added = add(&dir, "tenants").await.unwrap();
    assert!(added.contains("public, site, tenant"), "{added}");
    ok(&dir, &["check"]).await;
    ok(&dir, &["migrate", "up", "--db", &db.url]).await;

    let everyone = [
        user("u1", "ana@example.com", "main"),
        user("u2", "bia@example.com", "main"),
    ];
    assert_eq!(db.users().await, everyone);
    let identities = db
        .sql("SELECT subject, user_id, tenant_id FROM blok_auth_identities")
        .await
        .unwrap();
    assert_eq!(
        identities,
        [json!({ "subject": "s1", "user_id": "u1", "tenant_id": "main" })]
    );

    a_new_tenant_is_apart_from_main(&dir, &db).await;
    db.store.close().await;
    std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
}

/// `psql` on the test server: `CREATE DATABASE` cannot run in the transaction the store opens.
fn psql(server: &str, sql: &str) {
    let mut cmd = std::process::Command::new("psql");
    let out = cmd.args(["-q", server, "-c", sql]).output().unwrap();
    assert!(out.status.success(), "{sql}: {out:?}");
}

/// Runs `test` on a fresh database, when there is a server.
async fn on_postgres<F: Future<Output = ()>>(label: &str, test: impl FnOnce(String) -> F) {
    let Ok(server) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let name = format!("blok_tenants_{label}_{}", nanos());
    psql(&server, &format!("CREATE DATABASE {name}"));
    let (base, _) = server.rsplit_once('/').unwrap();
    test(format!("{base}/{name}")).await;
    psql(&server, &format!("DROP DATABASE {name} WITH (FORCE)"));
}

#[tokio::test]
async fn an_app_with_users_opts_in_on_sqlite() {
    an_app_with_users_opts_in("sqlite", None).await;
}

#[tokio::test]
async fn an_app_with_users_opts_in_on_postgres() {
    on_postgres("optin", |url| {
        an_app_with_users_opts_in("postgres", Some(url))
    })
    .await;
}

/// The guide's migration for an app that kept tenants apart by storing `shop-a/ana@example.com`.
async fn a_prefix_in_the_e_mail_becomes_the_tenant(label: &str, db: Option<String>) {
    let guide = include_str!("../../../docs/guides/auth-tenants.md");
    let (_, rest) = guide.split_once("```sql conversion\n").unwrap();
    let (migration, _) = rest.split_once("```").unwrap();

    let dir = app(label, "").await;
    let db = Db::of(&dir, db).await;
    ok(&dir, &["migrate", "new", "shops"]).await;
    let shops = "CREATE TABLE shops (id TEXT PRIMARY KEY, host TEXT NOT NULL UNIQUE);";
    std::fs::write(dir.join("migrations/0007_shops.sql"), shops).unwrap();
    ok(&dir, &["migrate", "up", "--db", &db.url]).await;
    // `shop` is the start of `shop-a`: only the whole id before the `/` counts.
    db.sql("INSERT INTO shops VALUES ('shop', 'shop.example'), ('shop-a', 'A.example')")
        .await
        .unwrap();
    db.add_user("u1", "shop/ana@example.com").await;
    db.add_user("u2", "shop-a/ana@example.com").await;
    db.add_user("u3", "bia@example.com").await;

    add(&dir, "tenants").await.unwrap();
    ok(&dir, &["migrate", "new", "tenants_from_prefix"]).await;
    let file = dir.join("migrations/0011_tenants_from_prefix.sql");
    assert!(file.exists(), "it runs after the block's migrations");
    std::fs::write(file, migration).unwrap();
    ok(&dir, &["migrate", "up", "--db", &db.url]).await;
    let everyone = [
        user("u1", "ana@example.com", "shop"),
        user("u2", "ana@example.com", "shop-a"),
        user("u3", "bia@example.com", "main"),
    ];
    assert_eq!(db.users().await, everyone);
    db.signs_in(&dir, "shop.example", "ana@example.com", "u1")
        .await;
    db.signs_in(&dir, "a.example", "ana@example.com", "u2")
        .await;
    db.store.close().await;
    std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
}

#[tokio::test]
async fn a_prefix_in_the_e_mail_becomes_the_tenant_on_sqlite() {
    a_prefix_in_the_e_mail_becomes_the_tenant("prefix", None).await;
}

#[tokio::test]
async fn a_prefix_in_the_e_mail_becomes_the_tenant_on_postgres() {
    on_postgres("prefix", |url| {
        a_prefix_in_the_e_mail_becomes_the_tenant("prefix-pg", Some(url))
    })
    .await;
}

/// On `SQLite` the migration makes the users table again, which would run the app's `ON DELETE`.
#[tokio::test]
async fn on_sqlite_an_app_with_keys_to_the_users_table_is_stopped_before_any_change() {
    let dir = app("keys", "").await;
    ok(&dir, &["migrate", "up"]).await;
    let db = Db::sqlite(&dir).await;
    db.add_user("u1", "ana@example.com").await;
    for own in [
        "CREATE TABLE notes (id TEXT, owner TEXT REFERENCES blok_auth_users (id) ON DELETE CASCADE)",
        "INSERT INTO notes VALUES ('n1', 'u1')",
    ] {
        db.sql(own).await.unwrap();
    }
    add(&dir, "tenants").await.unwrap();
    let stopped = cli(&dir, &["migrate", "up"]).await.unwrap_err();
    assert!(
        stopped.message.contains("foreign keys to blok_auth_users"),
        "{}",
        stopped.message
    );
    assert_eq!(
        db.users().await,
        [user("u1", "ana@example.com", "main")],
        "the users stay"
    );
    assert_eq!(db.sql("SELECT id FROM notes").await.unwrap().len(), 1);
    db.store.close().await;
    std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
}

#[tokio::test]
async fn a_new_app_with_tenants_passes_its_own_checks() {
    let dir = app(
        "fresh",
        "code,magic-link,api-keys,totp,oidc,passkeys,tenants",
    )
    .await;
    ok(&dir, &["check"]).await;
    ok(&dir, &["doctor", "--workflows"]).await;
    ok(&dir, &["test", "--properties"]).await;
    if let Ok(server) = std::env::var("BLOK_TEST_POSTGRES_URL") {
        ok(&dir, &["test", "--properties", "--db", &server]).await;
    }
    std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
}

#[tokio::test]
async fn tenants_and_provider_are_refused_together_in_either_order() {
    for (first, second) in [("tenants", "provider"), ("provider", "tenants")] {
        let dir = app(first, first).await;
        let refused = add(&dir, second).await.unwrap_err();
        assert!(refused.message.contains("not both"), "{}", refused.message);
        std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    }
}

#[tokio::test]
async fn an_access_rule_the_app_already_has_is_kept_and_named() {
    let dir = app("rule", "").await;
    let file = dir.join("blok.json");
    let mut project: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    let own = json!({ "open": "The app's own words." });
    project["access"] = json!({ "public": own });
    std::fs::write(&file, project.to_string()).unwrap();
    let out = add(&dir, "tenants")
        .await
        .unwrap_or_else(|e| panic!("{}", e.message));
    assert!(out.contains("its own access rule public"), "{out}");
    let project: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(project["access"]["public"], own);
    assert!(project["access"]["tenant"].is_object());
    std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
}
