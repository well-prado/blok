//! App migrations and retention through `blokctl` (ADR 0029): `migrate new|up|status`, two
//! `serve --workers` replicas booting together on one database (Postgres when
//! `BLOK_TEST_POSTGRES_URL` is set, else one SQLite file), a changed migration stopping the boot,
//! retention deleting an old finished run from one replica, and `dev` applying a new file while
//! it serves. Ports 3140-3149.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines
)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use blok_cli::{Cli, execute_cli};
use blok_domain::HostOs;
use blok_engine::{FakeBinaryProbe, SqlGateway, SqlStatement};
use blok_store_sql::SqlStore;
use clap::Parser;
use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_blokctl");

fn project(label: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("blok-migrate-e2e-{label}-{nanos}"));
    std::fs::create_dir_all(dir.join("migrations")).unwrap();
    std::fs::write(
        dir.join("blok.json"),
        r#"{"name":"ledger","version":"0.1.0"}"#,
    )
    .unwrap();
    dir
}

async fn cli(dir: &Path, args: &[&str]) -> Result<String, blok_domain::BlokError> {
    let mut full = vec!["blokctl"];
    full.extend_from_slice(args);
    execute_cli(
        Cli::parse_from(full),
        dir,
        &FakeBinaryProbe::new(HostOs::MacOs),
    )
    .await
}

async fn query(url: &str, sql: &str) -> Value {
    let store = SqlStore::connect(url).await.unwrap();
    let st = SqlStatement {
        sql: sql.to_owned(),
        params: Vec::new(),
        expect: None,
    };
    let out = store.run(&[st]).await;
    store.close().await;
    Value::Array(
        out.unwrap()[0]
            .rows
            .iter()
            .cloned()
            .map(Value::Object)
            .collect(),
    )
}

/// A database for one test: a fresh schema of the configured Postgres, else a SQLite file.
/// Returns its URL and, on Postgres, what drops it.
async fn database(dir: &Path, label: &str) -> (String, Option<(String, String)>) {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        let file = format!("sqlite://{}?mode=rwc", dir.join("app.sqlite").display());
        return (file, None);
    };
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let schema = format!("blok_mig_e2e_{label}_{nanos}");
    query(&dsn, &format!("CREATE SCHEMA {schema}")).await;
    let sep = if dsn.contains('?') { '&' } else { '?' };
    let url = format!("{dsn}{sep}options=-c%20search_path%3D{schema}");
    (url, Some((dsn, format!("DROP SCHEMA {schema} CASCADE"))))
}

#[tokio::test]
async fn migrate_new_up_and_status() {
    let dir = project("cmds");
    let db = format!("sqlite://{}?mode=rwc", dir.join("app.sqlite").display());
    let db = db.as_str();
    assert_eq!(
        cli(&dir, &["migrate", "new", "create ledger"])
            .await
            .unwrap(),
        "Created migrations/0001_create_ledger.sql\n"
    );
    let err = cli(&dir, &["migrate", "up", "--db", db]).await.unwrap_err();
    assert_eq!(err.code, "migration_empty", "{}", err.message);
    let file = dir.join("migrations/0001_create_ledger.sql");
    let template = std::fs::read_to_string(&file).unwrap();
    std::fs::write(
        &file,
        format!("{template}CREATE TABLE ledger (id BIGINT PRIMARY KEY);\n"),
    )
    .unwrap();
    let status = cli(&dir, &["migrate", "status", "--db", db]).await.unwrap();
    assert!(
        status.contains("0001_create_ledger.sql") && status.contains("pending"),
        "{status}"
    );
    let up = cli(&dir, &["migrate", "up", "--db", db]).await.unwrap();
    assert!(up.contains("0001_create_ledger.sql"), "{up}");
    let up = cli(&dir, &["migrate", "up", "--db", db]).await.unwrap();
    assert!(up.starts_with("No pending migrations"), "{up}");
    let status = cli(&dir, &["migrate", "status", "--db", db]).await.unwrap();
    assert!(status.ends_with("1 applied, 0 pending\n"), "{status}");

    std::fs::write(&file, "CREATE TABLE ledger (id TEXT PRIMARY KEY);\n").unwrap();
    let status = cli(&dir, &["migrate", "status", "--db", db]).await.unwrap();
    assert!(status.contains("CHANGED"), "{status}");
    let err = cli(&dir, &["migrate", "up", "--db", db]).await.unwrap_err();
    assert_eq!(err.code, "migration_changed", "{}", err.message);
}

/// CORE-20: an operator runs a sweep once against the served database, journaled as `serve`'s runs.
/// BLOK-538: `dev` and `serve` stop on these, so `check` says them too.
#[tokio::test]
async fn check_refuses_migrations_the_host_would_not_apply() {
    let dir = project("check-order");
    let write = |name: &str, sql: &str| {
        std::fs::create_dir_all(dir.join("migrations")).unwrap();
        std::fs::write(dir.join("migrations").join(name), sql).unwrap();
    };
    write("0001_a.sql", "CREATE TABLE a (id TEXT);");
    cli(&dir, &["check"]).await.unwrap();
    write("0001_b.sql", "CREATE TABLE b (id TEXT);");
    let err = cli(&dir, &["check"]).await.unwrap_err();
    assert!(
        err.message
            .contains("migrations/0001_a.sql and migrations/0001_b.sql share one number"),
        "{err:?}"
    );
    let json = cli(&dir, &["check", "--json"]).await.unwrap_err();
    assert!(json.message.contains("\"bad-migration\""), "{json:?}");
    std::fs::remove_file(dir.join("migrations/0001_b.sql")).unwrap();
    write("0002_later.sql", "-- to write\n");
    let err = cli(&dir, &["check"]).await.unwrap_err();
    assert!(err.message.contains("holds no SQL yet"), "{err:?}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn run_db_runs_a_workflow_once_on_the_served_database() {
    let dir = project("run_db");
    let (db, drop) = database(&dir, "run_db").await;
    let table = "CREATE TABLE sweeps (id BIGINT PRIMARY KEY);\n";
    std::fs::write(dir.join("migrations/0001_sweeps.sql"), table).unwrap();
    std::fs::create_dir_all(dir.join("queries")).unwrap();
    let insert = "INSERT INTO sweeps (id) VALUES (:id)\n";
    std::fs::write(dir.join("queries/sweep.sql"), insert).unwrap();
    let wf = dir.join("workflows/v1/sweep/sweep.json");
    std::fs::create_dir_all(wf.parent().unwrap()).unwrap();
    let steps = json!([{ "name": "mark", "node": "db/write@1",
        "inputs": { "query": "sweep", "params": { "id": "${request.body.id}" } } }]);
    let text = json!({ "name": "sweep", "version": "1.0.0", "steps": steps }).to_string();
    std::fs::write(&wf, text).unwrap();
    let input = r#"{"id":7}"#;
    let sweep = [
        "run",
        "workflows/sweep@1",
        "--input",
        input,
        "--run-id",
        "once",
        "--db",
        &db,
    ];
    cli(&dir, &sweep).await.unwrap();
    let rows = query(&db, "SELECT id FROM sweeps").await;
    assert_eq!(rows, json!([{ "id": 7 }]));
    let runs = query(&db, "SELECT run_id, status FROM blok_runs").await;
    assert_eq!(runs, json!([{ "run_id": "once", "status": "completed" }]));
    assert!(!dir.join(".blok/dev.sqlite").exists());
    if let Some((admin, sql)) = drop {
        query(&admin, &sql).await;
    }
}

/// The tables the 2.x `sql` handlers of billing, notifications, webhooks and teams created on
/// their first call (verbatim), with one row each.
const BLOCKS_2X_TABLES: &str = "
CREATE TABLE IF NOT EXISTS blok_invoices (id TEXT PRIMARY KEY, amount_cents BIGINT NOT NULL,
  currency TEXT NOT NULL, status TEXT NOT NULL, adapter TEXT NOT NULL, created_at TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS blok_notifications (id TEXT PRIMARY KEY, recipient TEXT NOT NULL,
  message TEXT NOT NULL, channel TEXT NOT NULL, delivered BIGINT NOT NULL, created_at TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS blok_webhook_deliveries (id TEXT PRIMARY KEY, url TEXT NOT NULL,
  event TEXT NOT NULL, status BIGINT NOT NULL, created_at TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS blok_teams (id TEXT PRIMARY KEY, slug TEXT NOT NULL UNIQUE,
  name TEXT NOT NULL, owner_id TEXT NOT NULL, created_at TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS blok_team_members (team_id TEXT NOT NULL, user_id TEXT NOT NULL,
  role TEXT NOT NULL, created_at TEXT NOT NULL, PRIMARY KEY (team_id, user_id));
INSERT INTO blok_invoices VALUES ('inv_1', 1990, 'BRL', 'recorded', 'sql', 't');
INSERT INTO blok_notifications VALUES ('n_1', 'usr_1', 'oi', 'sql', 1, 't');
INSERT INTO blok_webhook_deliveries VALUES ('whd_1', 'https://x.test', 'e', 200, 't');
INSERT INTO blok_teams VALUES ('team_1', 'a-1', 'A', 'usr_1', 't');
INSERT INTO blok_team_members VALUES ('team_1', 'usr_1', 'owner', 't');
";

/// ADR 0044 / BLOK-58: an app whose 2.x block handlers created their tables (and has rows) runs
/// `upgrade block`, which adds each block's migration after the app's own; `migrate up` applies
/// them and every row is still there.
#[tokio::test]
async fn upgrading_2x_blocks_adds_their_migrations_and_keeps_every_row() {
    let dir = project("blocks-2x");
    let (db, drop_schema) = database(&dir, "blocks2x").await;
    let migration = dir.join("migrations/0001_app.sql");
    std::fs::write(
        &migration,
        "CREATE TABLE app_notes (id BIGINT PRIMARY KEY);\n",
    )
    .unwrap();
    cli(&dir, &["migrate", "up", "--db", &db]).await.unwrap();
    let blocks = ["billing", "notifications", "webhooks", "teams"];
    for slug in blocks {
        let current = blok_registry::find_builtin_block(slug).unwrap();
        let mut legacy = current.clone();
        legacy.version = "2.2.0".to_owned();
        legacy
            .files
            .retain(|f| !f.relative_path.starts_with("migrations/"));
        blok_registry::add_block(&dir, &legacy, "sql", false).unwrap();
    }
    let store = SqlStore::connect(&db).await.unwrap();
    for sql in BLOCKS_2X_TABLES
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let st = SqlStatement {
            sql: sql.to_owned(),
            params: Vec::new(),
            expect: None,
        };
        store.run(&[st]).await.unwrap();
    }
    store.close().await;

    for slug in blocks {
        let out = cli(&dir, &["upgrade", "block", &format!("@blok/{slug}")])
            .await
            .unwrap();
        assert!(out.contains(&format!("_blok_{slug}.sql")), "{out}");
    }
    let up = cli(&dir, &["migrate", "up", "--db", &db]).await.unwrap();
    let shipped = [
        "blok_billing",
        "blok_notifications",
        "blok_notifications_2",
        "blok_webhooks",
        "blok_teams",
    ];
    for (n, name) in shipped.iter().enumerate() {
        let file = format!("{:04}_{name}.sql", n + 2);
        assert!(dir.join("migrations").join(&file).exists(), "{file}");
        assert!(up.contains(&file), "{up}");
    }
    for (table, id) in [
        ("blok_invoices", "inv_1"),
        ("blok_notifications", "n_1"),
        ("blok_webhook_deliveries", "whd_1"),
        ("blok_teams", "team_1"),
    ] {
        let rows = query(&db, &format!("SELECT id FROM {table}")).await;
        assert_eq!(rows, json!([{ "id": id }]), "{table}");
    }
    let members = query(&db, "SELECT user_id, role FROM blok_team_members").await;
    assert_eq!(members, json!([{ "user_id": "usr_1", "role": "owner" }]));
    if let Some((dsn, drop)) = drop_schema {
        query(&dsn, &drop).await;
    }
}

/// `@blok/notifications` 3.0.0 to 4 on a database with 3.x rows: `upgrade block` adds only the
/// second migration, `migrate up` applies it, every 3.x row stays and the 4.x tables are there.
#[tokio::test]
async fn upgrading_notifications_3_to_4_keeps_every_row() {
    const V3: [&str; 5] = [
        "migrations/blok_notifications.sql",
        "nodes/v1/notifications/dispatch/dispatch.contract.json",
        "nodes/v1/notifications/dispatch/dispatch.mjs",
        "nodes/v1/notifications/dispatch/dispatch.test.json",
        "workflows/v1/notifications/send/send.json",
    ];
    let dir = project("notif-3to4");
    let (db, drop_schema) = database(&dir, "notif3to4").await;
    let current = blok_registry::find_builtin_block("notifications").unwrap();
    let mut v3 = current.clone();
    v3.version = "3.0.0".to_owned();
    v3.files.retain(|f| V3.contains(&f.relative_path.as_str()));
    blok_registry::add_block(&dir, &v3, "sql", false).unwrap();
    cli(&dir, &["migrate", "up", "--db", &db]).await.unwrap();
    let store = SqlStore::connect(&db).await.unwrap();
    let st = SqlStatement {
        sql: "INSERT INTO blok_notifications VALUES ('n_1', 'usr_1', 'oi', 'sql', 1, 't')"
            .to_owned(),
        params: Vec::new(),
        expect: None,
    };
    store.run(&[st]).await.unwrap();
    store.close().await;

    let out = cli(&dir, &["upgrade", "block", "@blok/notifications"])
        .await
        .unwrap();
    assert!(out.contains("_blok_notifications_2.sql"), "{out}");
    let up = cli(&dir, &["migrate", "up", "--db", &db]).await.unwrap();
    assert!(up.contains("_blok_notifications_2.sql"), "{up}");
    assert!(!up.contains("_blok_notifications.sql"), "{up}");
    let rows = query(&db, "SELECT id, recipient FROM blok_notifications").await;
    assert_eq!(rows, json!([{ "id": "n_1", "recipient": "usr_1" }]));
    for table in [
        "blok_notification_messages",
        "blok_notification_deliveries",
        "blok_notification_preferences",
    ] {
        let rows = query(&db, &format!("SELECT COUNT(*) AS n FROM {table}")).await;
        assert_eq!(rows, json!([{ "n": 0 }]), "{table}");
    }
    if let Some((dsn, drop)) = drop_schema {
        query(&dsn, &drop).await;
    }
}

struct Server {
    child: Child,
    log: PathBuf,
    port: u16,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Server {
    fn spawn(dir: &Path, args: &[&str], port: u16, env: &[(&str, &str)]) -> Self {
        let log = dir.join(format!("server-{port}.log"));
        let mut cmd = Command::new(BIN);
        cmd.arg("--cwd")
            .arg(dir)
            .args(args)
            .args(["--host", "127.0.0.1", "--port", &port.to_string()])
            .env_remove("DATABASE_URL")
            .env_remove("BLOK_DEV_WATCH")
            .env_remove("BLOK_RETENTION_AGE")
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log).unwrap());
        for (key, value) in env {
            cmd.env(key, value);
        }
        Self {
            child: cmd.spawn().unwrap(),
            log,
            port,
        }
    }

    fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    async fn healthy(&mut self) {
        let deadline = Instant::now() + Duration::from_mins(1);
        while Instant::now() < deadline {
            assert!(
                self.child.try_wait().unwrap().is_none(),
                "blokctl exited:\n{}",
                self.log()
            );
            let health = reqwest::get(format!("http://127.0.0.1:{}/health", self.port)).await;
            if health.is_ok_and(|res| res.status().is_success()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("blokctl never became healthy:\n{}", self.log());
    }
}

async fn wait_for(url: &str, sql: &str, expected: &Value, secs: u64) -> bool {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        if &query(url, sql).await == expected {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    false
}

/// Every boot would fail if a file ran twice: `CREATE TABLE` has no `IF NOT EXISTS`.
const LEDGER: &str = "CREATE TABLE ledger (id BIGINT PRIMARY KEY, amount_minor BIGINT NOT NULL);
CREATE TABLE boots (n BIGINT NOT NULL);
INSERT INTO boots (n) VALUES (1);\n";

#[tokio::test]
async fn serve_replicas_migrate_once_retain_from_one_and_refuse_a_changed_file() {
    let dir = project("serve");
    std::fs::write(dir.join("migrations/0001_ledger.sql"), LEDGER).unwrap();
    std::fs::write(
        dir.join("migrations/0002_refunds.sql"),
        "ALTER TABLE ledger ADD COLUMN refunded_minor BIGINT NOT NULL DEFAULT 0;\n",
    )
    .unwrap();
    let (db, drop_schema) = database(&dir, "serve").await;
    // A run that finished two days ago, for retention to find.
    SqlStore::connect(&db).await.unwrap().close().await;
    let two_days_ago = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis()
        - 2 * 86_400_000;
    query(
        &db,
        &format!(
            "INSERT INTO blok_runs (run_id, workflow_id, status, input_json, created_at_ms,
                updated_at_ms) VALUES ('old-run', 'pay@1', 'completed', '{{}}', {two_days_ago},
                {two_days_ago})"
        ),
    )
    .await;

    let serve = ["serve", "--db", &db, "--workers"];
    let env = [("BLOK_RETENTION_AGE", "1d")];
    let mut a = Server::spawn(&dir, &serve, 3140, &env);
    let mut b = Server::spawn(&dir, &serve, 3141, &env);
    a.healthy().await;
    b.healthy().await;
    assert_eq!(
        query(&db, "SELECT n FROM boots").await,
        json!([{ "n": 1 }]),
        "{}\n{}",
        a.log(),
        b.log()
    );
    let recorded = "SELECT version, name FROM blok_schema_migrations WHERE scope = 'app' \
                    ORDER BY version";
    assert_eq!(
        query(&db, recorded).await,
        json!([
            { "version": 1, "name": "0001_ledger.sql" },
            { "version": 2, "name": "0002_refunds.sql" }
        ])
    );
    let gone = "SELECT COUNT(*) AS n FROM blok_runs WHERE run_id = 'old-run'";
    assert!(
        wait_for(&db, gone, &json!([{ "n": 0 }]), 30).await,
        "retention never deleted the old run:\n{}\n{}",
        a.log(),
        b.log()
    );
    // The row goes before the line that says so is written: wait for that line, then count.
    let passes = || {
        let logs = [a.log(), b.log()];
        let said = |log: &&String| log.contains("[blok-retention] deleted 1 runs");
        logs.iter().filter(said).count()
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while passes() == 0 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let deleted = passes();
    assert_eq!(
        deleted,
        1,
        "one replica holds the pass:\n{}\n{}",
        a.log(),
        b.log()
    );
    drop((a, b));

    std::fs::write(
        dir.join("migrations/0001_ledger.sql"),
        format!("{LEDGER}-- edited\n"),
    )
    .unwrap();
    let mut c = Server::spawn(&dir, &serve, 3142, &[]);
    let deadline = Instant::now() + Duration::from_mins(1);
    let status = loop {
        if let Some(status) = c.child.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "booted on a changed migration:\n{}",
            c.log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert!(!status.success());
    assert!(c.log().contains("migration_changed"), "{}", c.log());
    assert!(c.log().contains("0001_ledger.sql"), "{}", c.log());
    if let Some((dsn, drop_schema)) = drop_schema {
        query(&dsn, &drop_schema).await;
    }
}

#[tokio::test]
async fn dev_applies_a_new_migration_while_it_serves() {
    let dir = project("dev");
    std::fs::write(dir.join("migrations/0001_ledger.sql"), LEDGER).unwrap();
    let db = format!("sqlite://{}?mode=rwc", dir.join("dev.sqlite").display());
    let mut dev = Server::spawn(&dir, &["dev", "--db", &db], 3143, &[]);
    dev.healthy().await;
    std::fs::write(
        dir.join("migrations/0002_payouts.sql"),
        "CREATE TABLE payouts (id BIGINT PRIMARY KEY);\nINSERT INTO payouts (id) VALUES (7);\n",
    )
    .unwrap();
    assert!(
        wait_for(
            &db,
            "SELECT COUNT(*) AS n FROM blok_schema_migrations WHERE scope = 'app'",
            &json!([{ "n": 2 }]),
            15
        )
        .await,
        "dev never applied 0002:\n{}",
        dev.log()
    );
    assert_eq!(
        query(&db, "SELECT id FROM payouts").await,
        json!([{ "id": 7 }])
    );
    assert!(dev.log().contains("0002_payouts.sql"), "{}", dev.log());
}
