//! `blokctl check` on what connectors write: a step answers only for the errors it can raise
//! (BLOK-144), a contract's schema keyword the host does not check is named (BLOK-141), a
//! contract's `errorInputs` names its own errors and inputs, and a step reads a skipped step
//! under the same `if` (BLOK-151).
#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};

use blok_cli::{Cli, execute_cli};
use blok_domain::{BlokError, HostOs};
use blok_engine::FakeBinaryProbe;
use clap::Parser;
use serde_json::{Value, json};

fn fresh_dir(label: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("blok-check-types-e2e-{label}-{nanos}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn run(dir: &Path, args: &[&str]) -> Result<String, BlokError> {
    let probe = FakeBinaryProbe::new(HostOs::MacOs).with_binary("bun", "1.4.5");
    let mut full = vec!["blokctl"];
    full.extend_from_slice(args);
    execute_cli(Cli::parse_from(full), dir, &probe).await
}

fn write(dir: &Path, rel: &str, value: &Value) {
    let path = dir.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, serde_json::to_string_pretty(value).unwrap()).unwrap();
}

async fn project(label: &str) -> PathBuf {
    let dir = fresh_dir(label);
    run(&dir, &["init", ".", "--runtimes", "runtime.wasi"])
        .await
        .unwrap();
    dir
}

/// An `orders` table and `queries/orders/get.sql` reading it.
fn orders_query(dir: &Path) {
    std::fs::create_dir_all(dir.join("migrations")).unwrap();
    std::fs::write(
        dir.join("migrations/0001_orders.sql"),
        "CREATE TABLE orders (id TEXT PRIMARY KEY NOT NULL, total INTEGER NOT NULL, note TEXT);",
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("queries/orders")).unwrap();
    std::fs::write(
        dir.join("queries/orders/get.sql"),
        "SELECT id, total, note FROM orders WHERE id = :id",
    )
    .unwrap();
}

fn route(steps: &Value) -> Value {
    json!({
        "name": "Clock",
        "version": "1.0.0",
        "trigger": { "http": { "method": "GET", "path": "/clock" } },
        "steps": steps,
        "result": { "iso": "${now.iso}" }
    })
}

#[tokio::test]
async fn time_now_without_a_timezone_needs_no_unknown_timezone_status() {
    let dir = project("tz").await;
    let wf = "workflows/v1/clock/clock.json";
    write(
        &dir,
        wf,
        &route(&json!([{ "name": "now", "node": "time/now@1", "inputs": {} }])),
    );
    let out = run(&dir, &["check"]).await.unwrap();
    assert!(out.starts_with("Check OK"), "{out}");

    let zoned = json!([{ "name": "now", "node": "time/now@1",
        "inputs": { "timezone": "${request.query.tz}" } }]);
    write(&dir, wf, &route(&zoned));
    let err = run(&dir, &["check"]).await.unwrap_err();
    assert!(
        err.message.contains("can fail with \"unknown_timezone\""),
        "{}",
        err.message
    );
}

#[tokio::test]
async fn a_step_reads_a_skipped_step_under_the_same_if() {
    let dir = project("skip").await;
    let steps = |guard: Option<&str>| {
        let mut later = json!({ "name": "later", "node": "data/map@1",
            "inputs": { "at": "${now.iso}" } });
        if let Some(guard) = guard {
            later["if"] = json!(guard);
        }
        json!([
            { "name": "now", "node": "time/now@1", "if": "${request.query.clock} == 'on'", "inputs": {} },
            later
        ])
    };
    let wf = |guard: Option<&str>| {
        let mut wf = route(&steps(guard));
        wf["result"] = json!({ "at": "${later.at}" });
        wf
    };
    let path = "workflows/v1/clock/clock.json";
    write(&dir, path, &wf(Some("${request.query.clock} == 'on'")));
    let out = run(&dir, &["check"]).await.unwrap();
    assert!(out.starts_with("Check OK"), "{out}");
    write(&dir, path, &wf(None));
    let err = run(&dir, &["check"]).await.unwrap_err();
    assert!(
        err.message
            .contains("reads step \"now\", which may not have run"),
        "{}",
        err.message
    );
}

/// BLOK-355: a pattern that does not compile lets every value pass, so `check` names it in a
/// contract, a route's body and query (through a `$ref` too) and a step's `output`.
#[tokio::test]
async fn check_names_patterns_and_keywords_that_guard_nothing() {
    let dir = project("patterns").await;
    let text = |pattern: &str| json!({ "type": "string", "pattern": pattern });
    let contract = json!({
        "id": "shop/tag@1",
        "input": { "type": "object", "properties": { "code": text("^(?!no).*$") } },
        "output": { "type": "object", "additionalProperties": false,
            "properties": { "output": { "type": "string" } } },
        "errors": [], "effects": []
    });
    write(&dir, "nodes/v1/shop/tag/tag.contract.json", &contract);
    write(&dir, "schemas/slug.json", &text("^a[.*$"));
    let wf = json!({
        "name": "tag", "version": "1.0.0", "description": "Tags a product.",
        "trigger": { "http": { "method": "POST", "path": "/tags",
            "query": { "type": "object", "properties": { "slug": { "$ref": "../../../schemas/slug.json" } } },
            "body": { "type": "object", "properties": {
                "good": text("^p_[0-9]+$"), "other": { "type": "string", "not": { "const": "x" } } } } } },
        "steps": [{ "name": "tag", "node": "shop/tag@1", "inputs": { "code": "abc" },
            "output": { "type": "object", "properties": { "output": text("(a)\\1") } } }],
        "result": { "node": "n", "output": { "not": "a schema" } }
    });
    write(&dir, "workflows/v1/tag/tag.json", &wf);
    let out = run(&dir, &["check"]).await.unwrap();
    assert!(out.contains("Schemas: 4 warning(s)"), "{out}");
    for line in [
        "tag.contract.json: input properties.code: \"pattern\" \"^(?!no).*$\" is not checked by the host (look-around",
        "tag.json: query properties.slug: \"pattern\" \"^a[.*$\" is not checked by the host (unclosed character class)",
        "tag.json: body properties.other: \"not\" is not checked by the host;",
        "tag.json: step \"tag\" output properties.output: \"pattern\" \"(a)\\1\" is not checked by the host (backreferences",
    ] {
        assert!(out.contains(line), "{line}\n{out}");
    }
}

#[tokio::test]
async fn check_names_schema_keywords_the_host_does_not_check() {
    let dir = project("keywords").await;
    let contract = json!({
        "id": "shop/tag@1",
        "input": { "type": "object", "properties": {
            "kind": { "oneOf": [{ "const": "a" }, { "const": "b" }] },
            "code": { "type": "string", "not": { "const": "x" } }
        } },
        "output": { "type": "object", "additionalProperties": false, "properties": {} },
        "errors": [], "effects": []
    });
    write(&dir, "nodes/v1/shop/tag/tag.contract.json", &contract);
    let out = run(&dir, &["check"]).await.unwrap();
    assert!(out.contains("Schemas: 1 warning(s)"), "{out}");
    assert!(
        out.contains("tag.contract.json: input properties.code: \"not\" is not checked"),
        "{out}"
    );

    let mut wrong = contract.clone();
    wrong["input"]["properties"]["code"] = json!({ "type": "string" });
    wrong["errors"] = json!(["bad_code"]);
    wrong["errorInputs"] = json!({ "bad_code": ["kode"] });
    write(&dir, "nodes/v1/shop/tag/tag.contract.json", &wrong);
    let err = run(&dir, &["check"]).await.unwrap_err();
    assert!(
        err.message
            .contains("errorInputs \"bad_code\" names input \"kode\""),
        "{}",
        err.message
    );
}

/// ADR 0046 (BLOK-211/212): `check` describes `queries/*.sql` on the migrated database, so a
/// `db/query@1` step's rows carry their columns: a typo is a check error, a never-null column
/// fills a typed input, and `.blok/queries.d.ts` gives each query's row to TypeScript.
#[tokio::test]
async fn query_rows_are_typed_from_the_migrated_database() {
    let dir = project("query-types").await;
    orders_query(&dir);
    let wf = "workflows/v1/order/order.json";
    let order = |field: &str| {
        json!({
            "name": "Order",
            "version": "1.0.0",
            "trigger": { "http": { "method": "GET", "path": "/orders/:id" } },
            "steps": [{ "name": "order", "node": "db/query@1",
                "inputs": { "query": "orders/get", "params": { "id": "${request.params.id}" } } }],
            "result": { "total": format!("${{order.rows.0.{field}}}") }
        })
    };
    write(&dir, wf, &order("total"));
    run(&dir, &["check"]).await.unwrap();
    let ts = std::fs::read_to_string(dir.join(".blok/queries.d.ts")).unwrap();
    assert!(ts.contains("\"orders/get\""), "{ts}");
    assert!(ts.contains("\"total\": number;"), "{ts}");
    assert!(ts.contains("\"note\": string | null;"), "{ts}");

    // BLOK-287: a row always carries its columns, so a step that requires them takes the row.
    let mut closed = order("total");
    closed["steps"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "name": "use", "node": "shop/use@1",
        "inputs": { "rows": "${order.rows}" } }));
    let columns = json!({ "id": { "type": "string" }, "total": { "type": "integer" }, "note": {} });
    write(
        &dir,
        "nodes/v1/shop/use/use.contract.json",
        &json!({
            "id": "shop/use@1", "effects": [], "errors": [],
            "input": { "type": "object", "required": ["rows"], "properties": { "rows": {
                "type": "array", "items": { "type": "object", "properties": columns,
                    "required": ["id", "total", "note"] } } } },
            "output": { "type": "object", "additionalProperties": false, "properties": {} }
        }),
    );
    std::fs::write(
        dir.join("nodes/v1/shop/use/use.mjs"),
        "export default async function execute() { return {}; }",
    )
    .unwrap();
    write(&dir, wf, &closed);
    run(&dir, &["check"]).await.unwrap();

    write(&dir, wf, &order("totl"));
    let err = run(&dir, &["check"]).await.unwrap_err();
    assert!(err.message.contains("totl"), "{}", err.message);
}

/// BLOK-215: `check` keeps each query's row in `.blok/queries.json`, and a Go handler that runs
/// SQL builds against `OrdersGetRow`: it reads the row typed, and a field the query does not
/// return fails its build. Runs with `BLOK_POLYGLOT_E2E=1` and Go installed.
#[tokio::test]
async fn a_go_handler_builds_against_its_query_row() {
    let go = std::process::Command::new("go").arg("version").output();
    if std::env::var("BLOK_POLYGLOT_E2E").as_deref() != Ok("1") || go.is_err() {
        eprintln!("skip: BLOK_POLYGLOT_E2E=1 and go needed");
        return;
    }
    let dir = project("query-rows-go").await;
    orders_query(&dir);
    let node = "nodes/v1/order-total/order-total";
    write(
        &dir,
        &format!("{node}.contract.json"),
        &json!({
            "id": "orders/total@1",
            "input": { "type": "object", "required": ["id"], "additionalProperties": false,
                "properties": { "id": { "type": "string" } } },
            "output": { "type": "object", "required": ["total", "noted"], "additionalProperties": false,
                "properties": { "total": { "type": "integer" }, "noted": { "type": "boolean" } } },
            "errors": ["not_found"], "effects": ["db.read"]
        }),
    );
    write(
        &dir,
        &format!("{node}.test.json"),
        &json!({
            "node": "orders/total@1",
            "setup": [{ "sql": "INSERT INTO orders (id, total) VALUES ('o1', 1250)" }],
            "cases": [
                { "name": "reads the row", "input": { "id": "o1" },
                  "expect": { "output": { "total": 1250, "noted": false } } },
                { "name": "no row", "input": { "id": "nope" }, "expect": { "error": "not_found" } }
            ]
        }),
    );
    let handler = |field: &str| {
        format!(
            "package handler\n\nimport \"blokworker/blok\"\n\nfunc Execute(input Input, ctx map[string]any) (Output, error) {{\n\tres, err := blok.Sql(ctx, \"SELECT id, total, note FROM orders WHERE id = ?\", input.Id)\n\tif err != nil {{\n\t\treturn Output{{}}, err\n\t}}\n\trows, err := DecodeRows[OrdersGetRow](res.Rows)\n\tif err != nil {{\n\t\treturn Output{{}}, err\n\t}}\n\tif len(rows) == 0 {{\n\t\treturn Output{{}}, Fail(ErrNotFound, \"no order\")\n\t}}\n\treturn Output{{Total: rows[0].{field}, Noted: rows[0].Note != nil}}, nil\n}}\n"
        )
    };
    std::fs::write(dir.join(format!("{node}.go")), handler("Total")).unwrap();
    run(&dir, &["check"]).await.unwrap();
    let rows = std::fs::read_to_string(dir.join(".blok/queries.json")).unwrap();
    assert!(rows.contains("\"orders/get\""), "{rows}");
    let types =
        std::fs::read_to_string(dir.join(".blok/types/go/orders/total_v1/blok_types.go")).unwrap();
    assert!(types.contains("type OrdersGetRow struct"), "{types}");
    assert!(types.contains("Note *string"), "{types}");
    let out = run(&dir, &["test", "orders/total"]).await.unwrap();
    assert!(out.contains("2 passed, 0 failed"), "{out}");

    std::fs::write(dir.join(format!("{node}.go")), handler("Totl")).unwrap();
    let failed = run(&dir, &["test", "orders/total"]).await;
    let text = match failed {
        Ok(out) => out,
        Err(err) => err.message,
    };
    assert!(text.contains("Totl undefined"), "{text}");
}

/// BLOK-216: `blokctl check` catches the 3 workflow/SQL mistakes found on a fresh
/// `blokctl new shop --blueprint saas` app:
/// 1. typo in a narrowed step output (`${list.row}` even when `step.output` omits `additionalProperties: false`);
/// 2. reading a query-string (or body) field not declared in a closed `trigger.http.query`/`body` schema;
/// 3. SQL naming an unknown column (`ORDER BY created`) or omitting/adding columns against the step's `$ref` row schema.
async fn run_with_node(dir: &Path, args: &[&str]) -> Result<String, BlokError> {
    let probe = FakeBinaryProbe::new(HostOs::MacOs)
        .with_binary("node", "22.0.0")
        .with_binary("bun", "1.4.5");
    let mut full = vec!["blokctl"];
    full.extend_from_slice(args);
    execute_cli(Cli::parse_from(full), dir, &probe).await
}

async fn assert_check_fails(app: &Path, path: &Path, content: &str, needle: &str) {
    std::fs::write(path, content).unwrap();
    let err = run_with_node(app, &["check"]).await.unwrap_err();
    assert!(err.message.contains(needle), "{}", err.message);
}

async fn assert_sql_mutations(app: &Path) {
    let sql_path = app.join("queries/projects/list.sql");
    let sql_orig = std::fs::read_to_string(&sql_path).unwrap();
    assert_check_fails(
        app,
        &sql_path,
        &sql_orig.replace("ORDER BY id DESC", "ORDER BY created DESC"),
        "no such column: created",
    )
    .await;
    let cols = "SELECT id, name, description, archived, created_at, updated_at";
    let dropped = sql_orig.replace(cols, "SELECT id, description");
    assert_ne!(dropped, sql_orig);
    assert_check_fails(
        app,
        &sql_path,
        &dropped,
        "does not return required column(s): name, archived, created_at, updated_at",
    )
    .await;
    assert_check_fails(
        app,
        &sql_path,
        &sql_orig.replace(cols, &format!("{cols}, owner")),
        "not allowed by its output schema: owner",
    )
    .await;
    std::fs::write(&sql_path, &sql_orig).unwrap();
}

#[tokio::test]
async fn check_catches_step_output_typo_unknown_query_field_and_sql_column_mistakes() {
    let base = fresh_dir("blok-216");
    run_with_node(&base, &["new", "shop", "--blueprint", "saas"])
        .await
        .unwrap();
    let app = base.join("shop");
    assert!(
        run_with_node(&app, &["check"])
            .await
            .unwrap()
            .starts_with("Check OK")
    );
    assert!(run_with_node(&app, &["doctor"]).await.is_ok());

    let wf_path = app.join("workflows/v1/projects/list/list.json");
    let wf_orig = std::fs::read_to_string(&wf_path).unwrap();
    let list_json: Value = serde_json::from_str(&wf_orig).unwrap();
    assert_eq!(
        list_json["steps"][1]["output"]["additionalProperties"],
        json!(false)
    );
    assert_check_fails(
        &app,
        &wf_path,
        &wf_orig.replace("${list.rows}", "${list.row}"),
        "has no field \"row\"",
    )
    .await;

    let mut open_out = list_json;
    open_out["steps"][1]["output"]
        .as_object_mut()
        .unwrap()
        .remove("additionalProperties");
    open_out["steps"][2]["inputs"]["rows"] = json!("${list.row}");
    assert_check_fails(
        &app,
        &wf_path,
        &serde_json::to_string_pretty(&open_out).unwrap(),
        "has no field \"row\"",
    )
    .await;

    assert_check_fails(
        &app,
        &wf_path,
        &wf_orig.replace("${request.query.cursor}", "${request.query.curser}"),
        "\"request.query\" has no field \"curser\"",
    )
    .await;
    std::fs::write(&wf_path, &wf_orig).unwrap();

    assert_sql_mutations(&app).await;
    assert!(
        run_with_node(&app, &["check"])
            .await
            .unwrap()
            .starts_with("Check OK")
    );
}

/// Checking or preparing someone else's project never changes a file outside it (BLOK-369).
#[cfg(unix)]
#[tokio::test]
async fn a_project_cannot_make_check_or_deploy_init_write_outside_it() {
    use std::os::unix::fs::symlink;
    let dir = project("links").await;
    let outside = fresh_dir("links-outside");
    let mine = outside.join("mine");
    std::fs::write(&mine, "mine").unwrap();

    orders_query(&dir);
    let attached = outside.join("attached.sqlite");
    std::fs::write(
        dir.join("migrations/0002_attach.sql"),
        format!("ATTACH DATABASE '{}' AS other;", attached.display()),
    )
    .unwrap();
    let out = run(&dir, &["check"]).await.unwrap();
    assert!(out.contains("too many attached databases"), "{out}");
    assert!(!attached.exists());

    let types = dir.join(".blok/node.d.ts");
    std::fs::remove_file(&types).unwrap();
    symlink(&mine, &types).unwrap();
    let err = run(&dir, &["check"]).await.unwrap_err();
    assert_eq!(err.code, "link_outside_project", "{err:?}");

    std::fs::remove_file(dir.join("Dockerfile")).ok();
    symlink(&mine, dir.join("Dockerfile")).unwrap();
    let err = run(&dir, &["deploy", "init", "--target", "azure"])
        .await
        .unwrap_err();
    assert_eq!(err.code, "link_outside_project", "{err:?}");
    assert_eq!(std::fs::read_to_string(&mine).unwrap(), "mine");
}

/// BLOK-402: tables that exist only on Postgres leave a check without `--db` with the few queries
/// SQLite can run; it keeps the types it has and says so, also at the end of `upgrade`.
#[tokio::test]
async fn a_check_that_cannot_describe_typed_queries_keeps_their_types() {
    let dir = project("kept-types").await;
    std::fs::remove_dir_all(dir.join("migrations")).ok();
    orders_query(&dir);
    std::fs::rename(
        dir.join("migrations/0001_orders.sql"),
        dir.join("migrations/0001_orders.postgres.sql"),
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("queries/ops")).unwrap();
    std::fs::write(dir.join("queries/ops/one.sql"), "SELECT 1 AS one").unwrap();
    let row = json!({ "type": "object", "properties": {} });
    write(
        &dir,
        ".blok/queries.json",
        &json!({ "ops/one": row, "orders/get": row }),
    );
    std::fs::write(dir.join(".blok/queries.d.ts"), "// typed on Postgres\n").unwrap();
    let files = || {
        [".blok/queries.json", ".blok/queries.d.ts"]
            .map(|rel| std::fs::read_to_string(dir.join(rel)).unwrap())
    };
    let before = files();
    let upgrade = ["upgrade", "--no-self", "--skip-connectors"];
    for args in [&["check"][..], &upgrade[..]] {
        let out = run(&dir, args).await.unwrap();
        assert!(out.contains("cannot describe 1 of the queries"), "{out}");
        assert_eq!(files(), before, "{args:?}");
    }

    if let Ok(server) = std::env::var("BLOK_TEST_POSTGRES_URL") {
        let args = [&upgrade[..], &["--db", &server][..]].concat();
        let out = run(&dir, &args).await.unwrap();
        assert!(!out.contains("Query types:"), "{out}");
        assert!(files()[0].contains("\"note\""), "{}", files()[0]);
    }

    // A query the project no longer has is not a loss.
    std::fs::remove_file(dir.join("queries/orders/get.sql")).unwrap();
    let out = run(&dir, &["check"]).await.unwrap();
    assert!(!out.contains("Query types:"), "{out}");
    assert!(!files()[0].contains("orders/get"), "{}", files()[0]);
}
