//! ADR 0030: the `@blok/auth` handlers run for real (Node.js 22+, `node:sqlite`), with each
//! adapter: sign-in issues a short access token and a single-use refresh token; a refresh
//! rotates both; a spent token replayed after the grace ends its session.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::Path;
use std::process::Command;

use blok_registry::find_builtin_block;
use serde_json::Value;

const SECRET: &str = "ssssssssssssssssssssssssssssssss";
/// `hs256_kid(SECRET)`, pinned by `crates/blok-http/tests/jwt_auth.rs` too: issuer and verifier
/// must derive the same `kid`.
const KID: &str = "1c5407e603976059";

/// Signs up, refreshes, races, replays, expires; prints what each step returned.
const DRIVER: &str = r#"
import { DatabaseSync } from "node:sqlite";
const [, , adapter, dir] = process.argv;
const login = (await import(`${dir}/verify-credentials.mjs`)).default;
const refresh = (await import(`${dir}/refresh.mjs`)).default;
const jwt = { secret: "SECRET", issuer: "https://pay.example", audience: "payments" };
const file = `${dir}/${adapter}.sqlite`;
let db;
const raw = () => (db ??= new DatabaseSync(file));
let ctx = { connections: { jwt, db: { path: file } } };
if (adapter !== "memory") {
  // `ctx.sql` as the host runs it: `$n` placeholders, `{ rows, rowsAffected }`, lists in one go.
  const run = (text, params = []) => {
    const stmt = raw().prepare(text.replace(/\$(\d+)/g, "?$1"));
    if (/^\s*select/i.test(text)) return { rows: stmt.all(...params), rowsAffected: 0 };
    return { rows: [], rowsAffected: Number(stmt.run(...params).changes) };
  };
  const sql = async (text, params) =>
    Array.isArray(text) ? text.map((s) => run(s.sql, s.params)) : run(text, params);
  ctx = { connections: { jwt }, sql };
}
const outcome = async (p) => p.then(() => "ok", (e) => e.code ?? String(e));
const creds = { email: "a@b.dev", password: "pw-pw-pw-pw" };

const s1 = await login({ ...creds, allowSignup: true }, ctx);
const s2 = await refresh({ refreshToken: s1.refreshToken }, ctx);
const race = await outcome(refresh({ refreshToken: s1.refreshToken }, ctx));
const s3 = await refresh({ refreshToken: s2.refreshToken }, ctx);
raw().exec("UPDATE blok_auth_refresh_tokens SET used_at = used_at - 60 WHERE used_at IS NOT NULL");
const theft = await outcome(refresh({ refreshToken: s1.refreshToken }, ctx));
const afterTheft = await outcome(refresh({ refreshToken: s3.refreshToken }, ctx));
const s4 = await login(creds, ctx);
raw().exec("UPDATE blok_auth_refresh_tokens SET expires_at = 1 WHERE revoked_at IS NULL");
const ended = await outcome(refresh({ refreshToken: s4.refreshToken }, ctx));
const unknown = await outcome(refresh({ refreshToken: "rt_unknown" }, ctx));
const empty = await outcome(refresh({ refreshToken: "" }, ctx));
const dev = await login(creds, { ...ctx, connections: { ...ctx.connections, jwt: undefined } });
const part = (token, i) => JSON.parse(Buffer.from(token.split(".")[i], "base64url"));
const stored = raw().prepare("SELECT token_hash FROM blok_auth_refresh_tokens").all();
console.log(JSON.stringify({
  s1, s2, s3, race, theft, afterTheft, ended, unknown, empty, devToken: dev.token,
  header: part(s3.token, 0), claims: part(s3.token, 1),
  stored: stored.map((r) => r.token_hash),
}));
"#;

/// Each call in its own transaction, as a durable step's `ctx.sql` runs: a call that fails rolls
/// back everything it wrote, its CREATE TABLE too.
const ROLLBACK_DRIVER: &str = r#"
import { DatabaseSync } from "node:sqlite";
const [, , , dir] = process.argv;
const login = (await import(`${dir}/verify-credentials.mjs`)).default;
const db = new DatabaseSync(`${dir}/rollback.sqlite`);
const run = (text, params = []) => {
  const stmt = db.prepare(text.replace(/\$(\d+)/g, "?$1"));
  if (/^\s*select/i.test(text)) return { rows: stmt.all(...params), rowsAffected: 0 };
  return { rows: [], rowsAffected: Number(stmt.run(...params).changes) };
};
const sql = async (text, params) =>
  Array.isArray(text) ? text.map((s) => run(s.sql, s.params)) : run(text, params);
const ctx = { connections: { jwt: { secret: "SECRET" } }, sql };
const step = async (input) => {
  db.exec("BEGIN");
  try {
    const out = await login(input, ctx);
    db.exec("COMMIT");
    return out.userId ? "ok" : "no user";
  } catch (e) {
    db.exec("ROLLBACK");
    return e.code ?? String(e);
  }
};
const creds = { email: "a@b.dev", password: "pw-".repeat(3) + "pw" };
const unknown = await step(creds);
const signup = await step({ ...creds, allowSignup: true });
console.log(JSON.stringify({ unknown, signup }));
"#;

fn node_major() -> Option<u32> {
    let out = Command::new("node").arg("--version").output().ok()?;
    let version = String::from_utf8_lossy(&out.stdout);
    version
        .trim()
        .trim_start_matches('v')
        .split('.')
        .next()?
        .parse()
        .ok()
}

fn run_driver(adapter: &str, dir: &Path, script: &str) -> Value {
    let auth = find_builtin_block("@blok/auth").unwrap();
    std::fs::create_dir_all(dir).unwrap();
    for file in auth.files_for(adapter) {
        let path = Path::new(&file.relative_path);
        if path.extension().is_some_and(|ext| ext == "mjs")
            && let Some(name) = path.file_name()
        {
            let body = file.content.replace("{{ADAPTER}}", adapter);
            std::fs::write(dir.join(name), body).unwrap();
        }
    }
    let driver = dir.join("driver.mjs");
    std::fs::write(&driver, script.replace("SECRET", SECRET)).unwrap();
    let out = Command::new("node")
        .arg("--no-warnings")
        .arg(&driver)
        .arg(adapter)
        .arg(dir)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{adapter}: {stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_str(stdout.trim()).unwrap()
}

#[test]
fn auth_sessions_rotate_refresh_tokens_and_end_on_replay() {
    if node_major().is_none_or(|major| major < 22) {
        eprintln!("skipped: Node.js 22+ (node:sqlite) is not on PATH");
        return;
    }
    for adapter in ["sql", "memory"] {
        let dir = std::env::temp_dir().join(format!(
            "blok-auth-session-{adapter}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let out = run_driver(adapter, &dir, DRIVER);
        let _ = std::fs::remove_dir_all(&dir);

        let (s1, s3) = (&out["s1"], &out["s3"]);
        assert_eq!(s1["expiresIn"], 900, "{adapter}");
        assert_eq!(s3["userId"], s1["userId"], "{adapter}");
        assert_ne!(out["s2"]["refreshToken"], s1["refreshToken"], "{adapter}");
        let (header, claims) = (&out["header"], &out["claims"]);
        assert_eq!(
            (header["alg"].as_str(), header["kid"].as_str()),
            (Some("HS256"), Some(KID))
        );
        assert_eq!(claims["sub"], s1["userId"], "{adapter}");
        assert_eq!(
            claims["exp"].as_u64().unwrap() - claims["iat"].as_u64().unwrap(),
            900
        );
        assert_eq!(claims["iss"], "https://pay.example", "{adapter}");
        assert_eq!(claims["aud"], "payments", "{adapter}");

        let refused = Value::from("invalid_refresh_token");
        for step in ["race", "theft", "afterTheft", "ended", "unknown", "empty"] {
            assert_eq!(out[step], refused, "{adapter}: {step}");
        }
        assert!(out["devToken"].as_str().unwrap().starts_with("dev:"));
        let stored = out["stored"].to_string();
        for token in [&s1["refreshToken"], &s3["refreshToken"]] {
            assert!(
                !stored.contains(token.as_str().unwrap()),
                "{adapter} stores a token"
            );
        }
    }
}

#[test]
fn a_refused_sign_in_on_a_new_database_does_not_break_the_next_one() {
    if node_major().is_none_or(|major| major < 22) {
        eprintln!("skipped: Node.js 22+ (node:sqlite) is not on PATH");
        return;
    }
    let dir = std::env::temp_dir().join(format!("blok-auth-rollback-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let out = run_driver("sql", &dir, ROLLBACK_DRIVER);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(out["unknown"], "invalid_credentials");
    assert_eq!(
        out["signup"], "ok",
        "the tables went with the rolled-back step: {out}"
    );
}
