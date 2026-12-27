//! `blokctl node publish|search|add|upgrade|remove`: one app publishes a node to a catalog folder
//! as a pack of its own, another app finds it and adds only it; a connector's node can be added
//! without the rest of the connector; a node that could not live alone is refused with every
//! reason at once.
#![allow(clippy::unwrap_used, clippy::too_many_lines)]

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
    let dir = std::env::temp_dir().join(format!("blok-node-catalog-e2e-{label}-{nanos}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn run(dir: &Path, args: &[&str]) -> Result<String, BlokError> {
    let probe = FakeBinaryProbe::new(HostOs::MacOs).with_binary("bun", "1.4.5");
    let mut full = vec!["blokctl"];
    full.extend_from_slice(args);
    execute_cli(Cli::parse_from(full), dir, &probe).await
}

fn read_json(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

const SLUGIFY: &str = "import slug from \"slugify\";\n\nexport default async function execute(input) {\n  return { slug: slug(input.text, { lower: true }) };\n}\n";

/// An app holding `text/slugify@1`: contract, handler and its test.
fn write_slugify(app: &Path, handler: &str) {
    let dir = app.join("nodes/v1/text/slugify");
    std::fs::create_dir_all(&dir).unwrap();
    let contract = json!({
        "id": "text/slugify@1",
        "description": "Turns a title into a URL slug. Lowercase, dashes, no accents.",
        "input": { "type": "object", "required": ["text"], "additionalProperties": false,
            "properties": { "text": { "type": "string" } } },
        "output": { "type": "object", "additionalProperties": false, "required": ["slug"],
            "properties": { "slug": { "type": "string" } } },
        "errors": [],
        "effects": []
    });
    std::fs::write(dir.join("slugify.contract.json"), contract.to_string()).unwrap();
    std::fs::write(dir.join("slugify.ts"), handler).unwrap();
    let test = json!([{ "name": "accents", "input": { "text": "Olá Mundo" }, "output": { "slug": "ola-mundo" } }]);
    std::fs::write(dir.join("slugify.test.json"), test.to_string()).unwrap();
    let package =
        json!({ "private": true, "type": "module", "dependencies": { "slugify": "1.6.6" } });
    std::fs::write(app.join("package.json"), package.to_string()).unwrap();
}

#[tokio::test]
async fn a_published_node_is_found_and_added_alone_by_another_app() {
    let catalog = fresh_dir("catalog");
    let to = catalog.to_str().unwrap();
    let author = fresh_dir("author");
    write_slugify(&author, SLUGIFY);

    let out = run(
        &author,
        &[
            "node",
            "publish",
            "text/slugify@1",
            "--to",
            to,
            "--keywords",
            "url,seo",
        ],
    )
    .await
    .unwrap();
    // BLOK-146: the id already ends in its major; the version stands apart, never `@1@1.0.0`.
    assert!(
        out.contains("Published text/slugify@1 version 1.0.0 to"),
        "{out}"
    );
    assert!(out.contains("tag it `text/slugify@1.0.0`"), "{out}");
    assert!(!out.contains("@1@"), "{out}");
    let pack = catalog.join("nodes/text/slugify");
    assert_eq!(
        std::fs::read_to_string(pack.join("nodes/v1/text/slugify/slugify.ts")).unwrap(),
        SLUGIFY
    );
    assert!(
        pack.join("nodes/v1/text/slugify/slugify.test.json")
            .exists()
    );
    let manifest = read_json(&pack.join("node.json"));
    assert_eq!(manifest["version"], "1.0.0");
    assert_eq!(manifest["dependencies"]["slugify"], "1.6.6");
    assert!(
        std::fs::read_to_string(pack.join("CHANGELOG.md"))
            .unwrap()
            .contains("## 1.0.0")
    );
    assert!(
        std::fs::read_to_string(pack.join("README.md"))
            .unwrap()
            .contains("blokctl node add text/slugify@1")
    );
    let index = read_json(&catalog.join("index.json"));
    assert_eq!(index["nodes"][0]["id"], "text/slugify@1");
    assert_eq!(index["nodes"][0]["path"], "nodes/text/slugify");
    let doc = std::fs::read_to_string(catalog.join("NODES.md")).unwrap();
    assert!(
        doc.contains("## text/slugify@1") && doc.contains("`text` string (required)"),
        "{doc}"
    );

    let same = run(&author, &["node", "publish", "text/slugify@1", "--to", to])
        .await
        .unwrap();
    assert!(same.contains("nothing to publish"), "{same}");
    let v2 = SLUGIFY.replace("lower: true", "lower: true, strict: true");
    write_slugify(&author, &v2);
    let out = run(
        &author,
        &[
            "node",
            "publish",
            "text/slugify@1",
            "--to",
            to,
            "--message",
            "Strict.",
        ],
    )
    .await
    .unwrap();
    assert!(out.contains("@1.0.1"), "{out}");
    let err = run(
        &author,
        &[
            "node",
            "publish",
            "text/slugify@1",
            "--to",
            to,
            "--version",
            "1.0.1",
        ],
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, "node_version_invalid");

    let app = fresh_dir("app");
    run(&app, &["init", "--runtimes", "runtime.bun"])
        .await
        .unwrap();
    let found = run(&app, &["node", "search", "seo", "--from", to])
        .await
        .unwrap();
    assert!(found.contains("text/slugify@1  node@1.0.1"), "{found}");
    let listed: Value = serde_json::from_str(
        &run(&app, &["node", "search", "slug", "--json", "--from", to])
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(listed[0]["add"], "blokctl node add text/slugify@1");

    let out = run(&app, &["node", "add", "text/slugify@1", "--from", to])
        .await
        .unwrap();
    assert!(
        out.contains("Added text/slugify@1 version 1.0.1 from"),
        "{out}"
    );
    assert!(!out.contains("@1@"), "{out}");
    assert_eq!(
        std::fs::read_to_string(app.join("nodes/v1/text/slugify/slugify.ts")).unwrap(),
        v2
    );
    let lock = read_json(&app.join("blok.lock"));
    assert_eq!(lock["nodes"]["text/slugify@1"]["version"], "1.0.1");
    assert_eq!(
        read_json(&app.join("package.json"))["dependencies"]["slugify"],
        "1.6.6"
    );
    assert!(app.join("blocks/node-text-slugify.block.json").exists());
    run(&app, &["check"]).await.unwrap();

    let out = run(&app, &["node", "remove", "text/slugify@1"])
        .await
        .unwrap();
    assert!(out.contains("Removed text/slugify@1"), "{out}");
    assert!(!app.join("nodes/v1/text/slugify/slugify.ts").exists());
    assert!(read_json(&app.join("blok.lock")).get("nodes").is_none());
}

#[tokio::test]
async fn a_node_that_cannot_live_alone_is_refused_with_every_reason() {
    let catalog = fresh_dir("refused");
    let author = fresh_dir("refused-author");
    let dir = author.join("nodes/v1/shop/price");
    std::fs::create_dir_all(&dir).unwrap();
    let contract = json!({ "id": "shop/price@1", "description": "Prices an order.",
        "output": { "type": "object", "properties": { "total": { "type": "number" } } } });
    std::fs::write(dir.join("price.contract.json"), contract.to_string()).unwrap();
    std::fs::write(
        dir.join("price.ts"),
        "import { db } from \"../../lib/db\";\nexport default async function execute() { return { total: Number(process.env.TAX) }; }\n",
    )
    .unwrap();

    let err = run(
        &author,
        &[
            "node",
            "publish",
            "shop/price@1",
            "--to",
            catalog.to_str().unwrap(),
        ],
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, "node_not_publishable");
    for reason in [
        "\"errors\"",
        "\"effects\"",
        "open object",
        "no test",
        "process.env",
        "outside its folder",
    ] {
        assert!(err.message.contains(reason), "{reason}: {}", err.message);
    }
    assert!(
        !catalog.join("index.json").exists(),
        "nothing is written when refused"
    );
    let err = run(&author, &["node", "publish", "shop/nope@1", "--to", "x"])
        .await
        .unwrap_err();
    assert_eq!(err.code, "node_not_found");
    let err = run(&author, &["node", "add", "nope"]).await.unwrap_err();
    assert_eq!(err.code, "node_id_invalid");
}

#[tokio::test]
async fn one_node_of_a_connector_comes_with_its_helpers_and_nothing_else() {
    let catalog = fresh_dir("connector");
    let root = catalog.join("connectors/dev/pinger/nodes/v1/pinger");
    for (path, body) in [
        (
            "ping/ping.ts",
            "import { call } from \"../lib/client\";\nexport default async function execute(i, ctx) { return { pong: await call(ctx) }; }\n",
        ),
        (
            "status/status.ts",
            "export default async function execute() { return {}; }\n",
        ),
        (
            "lib/client.ts",
            "export async function call() { return \"pong\"; }\n",
        ),
    ] {
        let file = root.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, body).unwrap();
    }
    let contract = |id: &str| {
        json!({ "id": id, "description": format!("{id}. Pings."), "input": { "type": "object" },
        "output": { "type": "object", "additionalProperties": false, "properties": {} },
        "errors": [], "effects": ["network"] })
    };
    let index = json!({ "connectors": [{ "name": "pinger", "version": "0.3.0", "category": "dev",
        "description": "Ping.", "keywords": ["ping"], "path": "connectors/dev/pinger",
        "nodes": [contract("pinger/ping@1"), contract("pinger/status@1")] }] });
    std::fs::write(catalog.join("index.json"), index.to_string()).unwrap();
    for name in ["ping", "status"] {
        let id = format!("pinger/{name}@1");
        std::fs::write(
            root.join(format!("{name}/{name}.contract.json")),
            contract(&id).to_string(),
        )
        .unwrap();
    }
    let from = catalog.to_str().unwrap();
    let app = fresh_dir("connector-app");
    run(&app, &["init", "--runtimes", "runtime.nodejs"])
        .await
        .unwrap();

    let found = run(&app, &["node", "search", "status", "--from", from])
        .await
        .unwrap();
    assert!(
        found.contains("pinger/status@1  connector pinger@0.3.0"),
        "{found}"
    );
    let out = run(&app, &["node", "add", "pinger/ping@1", "--from", from])
        .await
        .unwrap();
    assert!(out.contains("(connector pinger)"), "{out}");
    assert!(app.join("nodes/v1/pinger/ping/ping.ts").exists());
    let helper = app.join("nodes/v1/pinger/lib/client.ts");
    assert!(helper.exists());
    // BLOK-529: Node.js runs it, until its code asks for Bun itself.
    let enabled = |app: &Path| read_json(&app.join("blok.json"))["runtimes"]["enabled"].clone();
    assert!(enabled(&app).get("runtime.bun").is_none(), "{out}");
    run(&app, &["check"]).await.unwrap();
    let sql =
        "import { SQL } from \"bun\";\nexport async function call() { return String(SQL); }\n";
    std::fs::write(&helper, sql).unwrap();
    let err = run(&app, &["check"]).await.unwrap_err();
    let why = "pinger/ping@1: nodes/v1/pinger/lib/client.ts imports from \"bun\"";
    assert!(err.message.contains(why), "{err:?}");
    std::fs::write(root.join("lib/client.ts"), sql).unwrap();
    let other = fresh_dir("connector-app-bun");
    run(&other, &["init", "--runtimes", "runtime.nodejs"])
        .await
        .unwrap();
    let out = run(&other, &["node", "add", "pinger/ping@1", "--from", from])
        .await
        .unwrap();
    assert!(out.contains("Enabled runtime.bun"), "{out}");
    assert!(enabled(&other).get("runtime.bun").is_some(), "{out}");
    run(&other, &["check"]).await.unwrap();
    assert!(
        !app.join("nodes/v1/pinger/status").exists(),
        "only the node asked for"
    );
    let err = run(
        &app,
        &[
            "node",
            "add",
            "pinger/ping@1",
            "--version",
            "9.9.9",
            "--from",
            from,
        ],
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, "node_version_not_found");
}

/// BLOK-387: a node comes with the shared modules it declares, whatever their major, and the ones
/// those use; two nodes of one connector share them, and removing one leaves them to the other.
#[tokio::test]
async fn a_node_brings_the_modules_it_declares() {
    let catalog = fresh_dir("modules");
    let pack = catalog.join("connectors/ai/oracle/nodes");
    let contract = |id: &str, modules: &[&str]| {
        json!({ "id": id, "description": format!("{id}. Answers."), "input": { "type": "object" },
        "output": { "type": "object", "additionalProperties": false, "properties": {} },
        "errors": [], "effects": ["network"], "uses": { "modules": modules } })
    };
    let ask = contract("oracle/ask@2", &["oracle/lib@1"]);
    let list = contract("oracle/list@1", &["oracle/lib@1"]);
    let broken = contract("oracle/broken@1", &["oracle/nowhere@1"]);
    let code = "export default async function execute() { return {}; }\n";
    for (path, body) in [
        ("v2/oracle/ask/ask.contract.json", ask.to_string()),
        ("v2/oracle/ask/ask.ts", code.to_owned()),
        ("v1/oracle/list/list.contract.json", list.to_string()),
        ("v1/oracle/list/list.ts", code.to_owned()),
        ("v1/oracle/broken/broken.contract.json", broken.to_string()),
        ("v1/oracle/broken/broken.ts", code.to_owned()),
        (
            "v1/oracle/lib/module.json",
            json!({ "id": "oracle/lib@1", "uses": { "modules": ["oracle/wire@1"] } }).to_string(),
        ),
        (
            "v1/oracle/lib/client.ts",
            "export const x = 1;\n".to_owned(),
        ),
        (
            "v1/oracle/wire/module.json",
            json!({ "id": "oracle/wire@1" }).to_string(),
        ),
        ("v1/oracle/wire/wire.ts", "export const y = 1;\n".to_owned()),
    ] {
        let file = pack.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, body).unwrap();
    }
    let index = json!({ "connectors": [{ "name": "oracle", "version": "1.0.0", "category": "ai",
        "description": "Oracle.", "keywords": [], "path": "connectors/ai/oracle",
        "nodes": [ask, list, broken] }] });
    std::fs::write(catalog.join("index.json"), index.to_string()).unwrap();
    let from = catalog.to_str().unwrap();
    let app = fresh_dir("modules-app");
    run(&app, &["init", "--runtimes", "runtime.bun"])
        .await
        .unwrap();

    for id in ["oracle/ask@2", "oracle/list@1"] {
        run(&app, &["node", "add", id, "--from", from])
            .await
            .unwrap();
    }
    let shared = ["lib/module.json", "lib/client.ts", "wire/wire.ts"];
    let kept = || shared.map(|f| app.join("nodes/v1/oracle").join(f).exists());
    assert_eq!(kept(), [true; 3]);
    let err = run(&app, &["node", "add", "oracle/broken@1", "--from", from])
        .await
        .unwrap_err();
    assert_eq!(err.code, "node_module_missing", "{err}");

    run(&app, &["node", "remove", "oracle/ask@2"])
        .await
        .unwrap();
    assert!(!app.join("nodes/v2/oracle/ask/ask.ts").exists());
    assert_eq!(kept(), [true; 3], "the other node still uses them");
    run(&app, &["node", "remove", "oracle/list@1"])
        .await
        .unwrap();
    assert_eq!(kept(), [false; 3]);
}

/// BLOK-204/206: search lists a family interface before the nodes that implement it, and an
/// app holding a provider lets its steps name the interface (ADR 0045).
#[tokio::test]
async fn search_shows_the_interface_first_and_the_editor_schema_offers_it() {
    let catalog = fresh_dir("family");
    let contract = |id: &str| {
        json!({ "id": id, "description": format!("{id}. Sends one email."),
        "implements": "email/send@1", "input": { "type": "object" },
        "output": { "type": "object", "additionalProperties": false, "properties": {} },
        "errors": [], "effects": ["email"] })
    };
    let mut connectors = Vec::new();
    for (name, node) in [("smtp", "send"), ("resend", "send-email")] {
        let id = format!("{name}/{node}@1");
        let dir = catalog.join(format!("connectors/email/{name}/nodes/v1/{name}/{node}"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(format!("{node}.ts")),
            "export default async function execute() { return {}; }\n",
        )
        .unwrap();
        std::fs::write(
            dir.join(format!("{node}.contract.json")),
            contract(&id).to_string(),
        )
        .unwrap();
        connectors.push(
            json!({ "name": name, "version": "0.2.0", "category": "email",
            "description": "Mail.", "keywords": ["mail"],
            "path": format!("connectors/email/{name}"), "nodes": [contract(&id)] }),
        );
    }
    let index = json!({ "connectors": connectors });
    std::fs::write(catalog.join("index.json"), index.to_string()).unwrap();
    let from = catalog.to_str().unwrap();
    let app = fresh_dir("family-app");
    run(&app, &["init", "--runtimes", "runtime.bun"])
        .await
        .unwrap();

    let found = run(&app, &["node", "search", "email", "--from", from])
        .await
        .unwrap();
    let interface = found.find("email/send@1  interface").expect(&found);
    let provider = found.find("    - resend/send-email@1  connector resend@0.2.0");
    assert!(provider.is_some_and(|p| p > interface), "{found}");
    assert!(
        found.contains("    - smtp/send@1  connector smtp@0.2.0"),
        "{found}"
    );
    let nodes = found.find("Nodes:\n").expect(&found);
    assert!(nodes > interface, "{found}");
    let listed: Value = serde_json::from_str(
        &run(&app, &["node", "search", "smtp", "--json", "--from", from])
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(listed[0]["implements"], "email/send@1");
    let none = run(&app, &["node", "search", "geocode", "--from", from])
        .await
        .unwrap();
    assert!(
        !none.contains("interface"),
        "no provider, no interface: {none}"
    );

    run(&app, &["node", "add", "smtp/send@1", "--from", from])
        .await
        .unwrap();
    let schema = read_json(&app.join(".blok/project-workflow.schema.json"));
    let ids = &schema["$defs"]["step"]["properties"]["node"]["enum"];
    let ids: Vec<&str> = ids
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(ids.contains(&"email/send@1"), "{ids:?}");
    assert!(ids.contains(&"smtp/send@1"), "{ids:?}");
    assert!(!ids.contains(&"sms/send@1"), "{ids:?}");
}

/// BLOK-698: "place" is a word of `maps/search-place@1` and only the end of "replace"; the
/// terminal shows the best ones and says how many it left out, `--json` has them all.
#[tokio::test]
async fn search_puts_a_word_before_the_inside_of_another_and_prints_the_best() {
    let catalog = fresh_dir("ranked");
    let node = |id: String| json!({ "id": id, "description": "Does one thing.", "effects": [] });
    let docs: Vec<Value> = (10..40)
        .map(|n| node(format!("docs/replace-{n}@1")))
        .collect();
    let index = json!({ "connectors": [
        { "name": "docs", "version": "0.1.0", "nodes": docs },
        { "name": "maps", "version": "0.1.0", "nodes": [node("maps/search-place@1".to_owned())] }
    ] });
    std::fs::write(catalog.join("index.json"), index.to_string()).unwrap();
    let from = catalog.to_str().unwrap();

    let found = run(&catalog, &["node", "search", "place", "--from", from])
        .await
        .unwrap();
    assert!(found.starts_with("maps/search-place@1  "), "{found}");
    assert_eq!(found.matches("connector docs@").count(), 19, "{found}");
    assert!(found.contains("11 more match less well"), "{found}");
    let args = ["node", "search", "place", "--json", "--from", from];
    let all: Value = serde_json::from_str(&run(&catalog, &args).await.unwrap()).unwrap();
    assert_eq!(all.as_array().map(Vec::len), Some(31));
}
