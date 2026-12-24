//! `blokctl dev` writes the pages' props typed from the database it runs on (BLOK-285), as
//! `blokctl check` does, at its start and after a reload. On SQLite, in memory, and on Postgres
//! with `BLOK_TEST_POSTGRES_URL` (a login that may create databases), where the query is one only
//! Postgres reads.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::json;

const BIN: &str = env!("CARGO_BIN_EXE_blokctl");

struct Dev(Child);

impl Drop for Dev {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn write(dir: &Path, path: &str, text: &str) {
    let path = dir.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn blokctl(dir: &Path, args: &[&str]) {
    let mut cmd = Command::new(BIN);
    let out = cmd.arg("--cwd").arg(dir).args(args).output().unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "blokctl {args:?}: {said}");
}

fn page(title: &str) -> String {
    json!({
        "$schema": "../../../.blok/project-workflow.schema.json",
        "name": "orders", "version": "1.0.0", "description": "Lists the orders.",
        "trigger": { "http": { "method": "GET", "path": "/orders" } },
        "steps": [{ "name": "found", "node": "db/query@1", "inputs": { "query": "orders/list" } }],
        "result": { (title): "Orders", "orders": "${found.rows}" },
        "response": { "page": "Orders" }
    })
    .to_string()
}

fn project(tag: &str, query: &str) -> PathBuf {
    let name = format!("blok-pages-{tag}-{}", std::process::id());
    let dir = std::env::temp_dir().join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    blokctl(&dir, &["init", ".", "--runtimes", "runtime.wasi"]);
    write(
        &dir,
        "migrations/0001_orders.sql",
        "CREATE TABLE orders (id BIGINT NOT NULL PRIMARY KEY, sku TEXT NOT NULL);",
    );
    write(&dir, "queries/orders/list.sql", query);
    write(&dir, "workflows/v1/orders/orders.json", &page("title"));
    dir
}

/// `.blok/pages.d.ts` once it holds `title`, the page's workflow saved again until it does: the
/// first save may come before `dev` watches the folder, and it lets a burst of saves settle.
fn types_with(dir: &Path, title: &str) -> String {
    let needle = format!("{title}: string");
    let mut text = page(title);
    let until = Instant::now() + Duration::from_secs(30);
    loop {
        let types = std::fs::read_to_string(dir.join(".blok/pages.d.ts")).unwrap_or_default();
        if types.contains(&needle) {
            return types;
        }
        let log = std::fs::read_to_string(dir.join(".blok/dev.log")).unwrap_or_default();
        assert!(Instant::now() < until, "no {needle}: {types}\n{log}");
        text.push('\n');
        write(dir, "workflows/v1/orders/orders.json", &text);
        std::thread::sleep(Duration::from_secs(3));
    }
}

fn holds(tag: &str, query: &str, db: &[&str]) {
    let dir = project(tag, query);
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port().to_string();
    drop(free);
    let mut cmd = Command::new(BIN);
    cmd.arg("--cwd").arg(&dir);
    cmd.args(["dev", "--port", &port]).args(db);
    let _dev = Dev(cmd
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(dir.join(".blok/dev.log")).unwrap())
        .spawn()
        .unwrap());
    let first = types_with(&dir, "title");
    assert!(first.contains("sku: string"), "{tag}: {first}");
    let edited = types_with(&dir, "heading");
    assert!(edited.contains("sku: string"), "{tag}: {edited}");
    let _ = std::fs::remove_dir_all(&dir);
}

const PLAIN: &str = "SELECT id, sku FROM orders ORDER BY id";

#[test]
fn dev_types_the_pages_from_its_own_database() {
    holds("sqlite", PLAIN, &[]);
    holds("memory", PLAIN, &["--memory"]);
}

#[test]
fn dev_types_the_pages_from_postgres_when_dsn_configured() {
    let Ok(server) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let name = format!("blok_pages_{}", std::process::id());
    let (base, _) = server.rsplit_once('/').unwrap();
    let psql = |sql: &str| {
        let mut cmd = Command::new("psql");
        let out = cmd.args(["-q", &server, "-c", sql]).output().unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    psql(&format!("CREATE DATABASE {name}"));
    let only_postgres = "SELECT DISTINCT ON (id) id, sku FROM orders ORDER BY id";
    let done = std::panic::catch_unwind(|| {
        holds(
            "postgres",
            only_postgres,
            &["--db", &format!("{base}/{name}")],
        );
    });
    psql(&format!("DROP DATABASE {name} WITH (FORCE)"));
    done.unwrap();
}
