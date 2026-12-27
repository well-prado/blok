//! The outbound guard of `@blok/notifications` and `@blok/webhooks`, run in Node.js: a URL a
//! caller gives must not reach the server's own network, however its address is written. URL
//! parsing writes `[::ffff:169.254.169.254]` as `[::ffff:a9fe:a9fe]`, which a dual-stack socket
//! sends to the IPv4 metadata service.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::Path;
use std::process::Command;

use blok_registry::find_builtin_block;
use serde_json::Value;

/// Calls the handler on each URL; prints `{url: <error code or message>}`. The guard runs before
/// any database or secret is read, so a URL it lets through fails on the missing secret
/// (webhooks) instead.
const DRIVER: &str = r#"
const [, , handler, kind] = process.argv;
const { default: execute } = await import(handler);
const urls = JSON.parse(process.argv[4]);
const out = {};
for (const url of urls) {
  const input = kind === "webhooks" ? { url, event: "x" } : { recipient: url, message: "m" };
  try {
    await execute(input, { connections: {} });
    out[url] = "sent";
  } catch (e) {
    out[url] = e.code ?? e.message;
  }
}
console.log(JSON.stringify(out));
"#;

/// A name that leads to one address when it is checked and to another a moment later. Only the
/// checked one listens; prints what it got.
const REBINDING: &str = r#"
import dns from "node:dns";
import http from "node:http";
import { syncBuiltinESMExports } from "node:module";
const [, , handler, kind] = process.argv;
// Before the names are faked: `listen` looks its address up too.
const got = [];
const server = http.createServer((req, res) => {
  got.push(req.headers.host);
  req.resume();
  res.writeHead(204).end();
});
await new Promise((ready) => server.listen(0, "127.0.0.1", ready));
dns.promises.lookup = async () => [{ address: "127.0.0.1", family: 4 }];
dns.lookup = (_host, options, done) => {
  done ??= options;
  options.all ? done(null, [{ address: "127.0.0.2", family: 4 }]) : done(null, "127.0.0.2", 4);
};
syncBuiltinESMExports();
const { default: execute } = await import(handler);
const host = `hook.example.test:${server.address().port}`;
const url = `http://${host}/in`;
const input = kind === "webhooks" ? { url, event: "x", payload: {} } : { recipient: url, message: "m" };
const ctx = { connections: { webhooks: { secret: "made-up" } }, sql: async () => ({ rows: [] }) };
let answer;
try {
  answer = await execute(input, ctx);
} catch (e) {
  answer = e.message;
}
console.log(JSON.stringify({ reached: got.length === 1 && got[0] === host, answer }));
process.exit(0);
"#;

const INTERNAL: &[&str] = &[
    "http://169.254.169.254/latest/meta-data",
    "http://[::ffff:169.254.169.254]/latest",
    "http://[::ffff:a9fe:a9fe]/latest",
    "http://[0:0:0:0:0:ffff:7f00:1]/",
    "http://[::ffff:10.0.0.5]/",
    "http://[::127.0.0.1]/",
    "http://[64:ff9b::a9fe:a9fe]/",
    "http://[64:ff9b::10.0.0.5]/",
    "http://[64:ff9b:1::a00:5]/",
    "http://127.0.0.1/",
    "http://2130706433/",
    "http://0x7f.1/",
    "http://[::1]/",
    "http://[fd00::1]/",
    "http://[fe80::1]/",
    "http://localhost/",
];

fn node_ok() -> bool {
    Command::new("node")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn run(block: &str, adapter: &str, file: &str, kind: &str, urls: &[&str]) -> Value {
    let urls = serde_json::to_string(urls).unwrap();
    drive(DRIVER, block, adapter, file, kind, Some(&urls))
}

/// Runs `driver` on the handler. Without `urls`, private addresses are allowed: the driver listens on one.
fn drive(
    source_of_driver: &str,
    block: &str,
    adapter: &str,
    file: &str,
    kind: &str,
    urls: Option<&str>,
) -> Value {
    let template = find_builtin_block(block).unwrap();
    let source = template
        .files_for(adapter)
        .into_iter()
        .find(|f| f.relative_path.ends_with(file))
        .unwrap()
        .content
        .replace("{{ADAPTER}}", adapter);
    let dir = std::env::temp_dir().join(format!(
        "blok-guard-{kind}-{adapter}-{}-{}",
        urls.is_some(),
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let handler = dir.join("handler.mjs");
    std::fs::write(&handler, source).unwrap();
    let driver = dir.join("driver.mjs");
    std::fs::write(&driver, source_of_driver).unwrap();
    let out = Command::new("node")
        .arg("--no-warnings")
        .arg(&driver)
        .arg(Path::new(&handler))
        .arg(kind)
        .args(urls)
        .env(
            "BLOK_HTTP_ALLOW_PRIVATE",
            if urls.is_some() { "0" } else { "1" },
        )
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{block} ({adapter}): {stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_str(stdout.trim()).unwrap()
}

#[test]
fn block_handlers_refuse_the_servers_network_however_it_is_written() {
    if !node_ok() {
        eprintln!("skipped: Node.js is not on PATH");
        return;
    }
    let handlers = [
        ("@blok/webhooks", "deliver.mjs", "webhooks"),
        ("@blok/notifications", "dispatch.mjs", "notifications"),
    ];
    for (block, file, kind) in handlers {
        let adapters = find_builtin_block(block).unwrap().supported_adapters;
        for adapter in &adapters {
            let got = run(block, adapter, file, kind, INTERNAL);
            for url in INTERNAL {
                assert_eq!(
                    got[*url], "invalid_input",
                    "{block} ({adapter}) let {url} through"
                );
            }
        }
    }
    // A public address passes the guard and fails on the missing signing secret, before sending.
    let public = ["http://8.8.8.8/hook", "http://[2606:4700:4700::1111]/hook"];
    let got = run("@blok/webhooks", "sql", "deliver.mjs", "webhooks", &public);
    for url in public {
        let why = got[url].as_str().unwrap();
        assert!(why.contains("no `secret`"), "{url}: {why}");
    }
}

#[test]
fn block_handlers_send_to_the_address_they_checked() {
    if !node_ok() {
        eprintln!("skipped: Node.js is not on PATH");
        return;
    }
    let handlers = [
        ("@blok/webhooks", "deliver.mjs", "webhooks"),
        ("@blok/notifications", "dispatch.mjs", "notifications"),
    ];
    for (block, file, kind) in handlers {
        let got = drive(REBINDING, block, "sql", file, kind, None);
        assert_eq!(got["reached"], true, "{block}: {}", got["answer"]);
    }
}
