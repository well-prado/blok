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
    let template = find_builtin_block(block).unwrap();
    let source = template
        .files_for(adapter)
        .into_iter()
        .find(|f| f.relative_path.ends_with(file))
        .unwrap()
        .content
        .replace("{{ADAPTER}}", adapter);
    let dir = std::env::temp_dir().join(format!(
        "blok-guard-{kind}-{adapter}-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let handler = dir.join("handler.mjs");
    std::fs::write(&handler, source).unwrap();
    let driver = dir.join("driver.mjs");
    std::fs::write(&driver, DRIVER).unwrap();
    let out = Command::new("node")
        .arg("--no-warnings")
        .arg(&driver)
        .arg(Path::new(&handler))
        .arg(kind)
        .arg(serde_json::to_string(urls).unwrap())
        .env_remove("BLOK_HTTP_ALLOW_PRIVATE")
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
