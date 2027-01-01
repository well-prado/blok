//! ADR 0030: the `@blok/auth` handlers run for real (Node.js 22+, `node:sqlite`), with each
//! adapter: sign-in issues a short access token and a single-use refresh token; a refresh
//! rotates both; a spent token replayed after the grace ends its session.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::Path;
use std::process::Command;

use blok_registry::{block_features, find_builtin_block, with_features};
use serde_json::Value;

const SECRET: &str = "ssssssssssssssssssssssssssssssss";
/// `hs256_kid(SECRET)`, pinned by `crates/blok-http/tests/jwt_auth.rs` too: issuer and verifier
/// must derive the same `kid`.
const KID: &str = "1c5407e603976059";

/// Signs up, refreshes, races, replays, expires; prints what each step returned.
const DRIVER: &str = r#"
import { DatabaseSync } from "node:sqlite";
import { readFileSync } from "node:fs";
const [, , adapter, dir] = process.argv;
const node = async (name) => (await import(`${dir}/nodes/v1/auth/${name}/${name}.mjs`)).default;
const login = await node("verify-credentials");
const refresh = await node("refresh");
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
  const guarded = ({ sql, params, expect }) => {
    const out = run(sql, params);
    if (expect && out.rowsAffected !== expect.rows) throw Object.assign(new Error("expect"), { code: "sql_expect_failed" });
    return out;
  };
  const sql = async (text, params) => (Array.isArray(text) ? text.map(guarded) : run(text, params));
  ctx = { connections: { jwt }, sql };
  // The block's migrations, as `serve`/`dev` apply them at boot: handlers run no DDL (ADR 0044).
  for (const m of ["blok_auth", "blok_auth_3", "blok_auth_3_1", "blok_auth_3_2", "blok_auth_3_3", "blok_auth_3_4", "blok_auth_3_5"]) raw().exec(readFileSync(`${dir}/migrations/${m}.sql`, "utf8"));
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

/// Writes the block's tree as `add block` ejects it (every feature but with `memory`, migrations
/// unnumbered) into `dir`, then runs `driver` there with Node.js.
fn run_driver(adapter: &str, dir: &Path, driver_source: &str) -> Value {
    let auth = find_builtin_block("@blok/auth").unwrap();
    let all: Vec<String> = block_features("auth")
        .iter()
        .filter(|f| adapter != "memory" && f.name != "tenants")
        .map(|f| f.name.to_owned())
        .collect();
    let auth = with_features(&auth, adapter, &all).unwrap();
    for file in auth.files_for(adapter) {
        let path = dir.join(&file.relative_path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, file.content.replace("{{ADAPTER}}", adapter)).unwrap();
    }
    let driver = dir.join("driver.mjs");
    std::fs::write(&driver, driver_source.replace("SECRET", SECRET)).unwrap();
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

/// Login by code, magic link, API keys and TOTP end to end, each ending in the session
/// `auth/issue-session@1` opens (project database, `sql` adapter).
const MODES_DRIVER: &str = r#"
import { DatabaseSync } from "node:sqlite";
import { readFileSync } from "node:fs";
const [, , adapter, dir] = process.argv;
const node = async (name) => (await import(`${dir}/nodes/v1/auth/${name}/${name}.mjs`)).default;
const lib = await import(`${dir}/nodes/v1/auth/lib/lib.mjs`);
const db = new DatabaseSync(`${dir}/modes.sqlite`);
for (const m of ["blok_auth", "blok_auth_3", "blok_auth_3_1", "blok_auth_3_2", "blok_auth_3_3", "blok_auth_3_4", "blok_auth_3_5"]) db.exec(readFileSync(`${dir}/migrations/${m}.sql`, "utf8"));
const run = (text, params = []) => {
  const stmt = db.prepare(text.replace(/\$(\d+)/g, "?$1"));
  if (/^\s*select/i.test(text)) return { rows: stmt.all(...params), rowsAffected: 0 };
  return { rows: [], rowsAffected: Number(stmt.run(...params).changes) };
};
const sql = async (text, params) => (Array.isArray(text) ? text.map((s) => run(s.sql, s.params)) : run(text, params));
// The TOTP secret is kept encrypted under totp-key (crypto/encrypt@1's format).
const totpKey = { secret: "ab".repeat(32), kid: "t1" };
const ctx = { connections: { jwt: { secret: "SECRET" }, "totp-key": totpKey }, sql };
const outcome = async (p) => p.then((v) => v, (e) => e.code ?? String(e));
const [issue, login, refresh, requestCode, verifyCode, magicLink, magicVerify, keyCreate, keyVerify, keyRevoke, enroll, challenge,
  disable, recoveryCodes] =
  await Promise.all(["issue-session", "verify-credentials", "refresh", "request-code", "verify-code", "magic-link",
    "magic-link-verify", "api-key-create", "api-key-verify", "api-key-revoke", "totp-enroll", "totp-challenge",
    "totp-disable", "totp-recovery-codes"].map(node));

// Login by code: a wrong try, the right code, then it is spent.
const sent = await requestCode({ email: "Ana@Example.com" }, ctx);
const wrong = await outcome(verifyCode({ email: "ana@example.com", code: sent.secret === "000000" ? "111111" : "000000" }, ctx));
const verified = await verifyCode({ email: "ana@example.com", code: sent.secret }, ctx);
const replayed = await outcome(verifyCode({ email: "ana@example.com", code: sent.secret }, ctx));
const codeSession = await issue({ email: verified.email, createIfMissing: true }, ctx);
const renewed = await refresh({ refreshToken: codeSession.refreshToken }, ctx);
const noPassword = await outcome(login({ email: "ana@example.com", password: "!!!!!!!!" }, ctx));

// Magic link: works once.
const link = await magicLink({ email: "bob@example.com" }, ctx);
const linked = await magicVerify({ token: link.token }, ctx);
const linkAgain = await outcome(magicVerify({ token: link.token }, ctx));
const linkSession = await issue({ email: linked.email, createIfMissing: true }, ctx);

// API keys: shown once, resolve to the owner, refused once revoked.
const key = await keyCreate({ userId: codeSession.userId, name: "CI", scopes: ["deploy"] }, ctx);
const owner = await keyVerify({ apiKey: key.apiKey }, ctx);
await keyRevoke({ userId: codeSession.userId, keyId: key.keyId }, ctx);
const revoked = await outcome(keyVerify({ apiKey: key.apiKey }, ctx));

// TOTP: enroll, confirm with a real code, then every sign-in asks for a fresh one.
const totp = await enroll({ userId: linkSession.userId, issuer: "Acme" }, ctx);
const now = Math.floor(Date.now() / 1000);
const code0 = lib.totpAt(totp.secret, Math.floor(now / 30) - 1);
const code1 = lib.totpAt(totp.secret, Math.floor(now / 30));
const confirmed = await challenge({ userId: linkSession.userId, code: code0 }, ctx);
const needsCode = await outcome(issue({ userId: linkSession.userId }, ctx));
const reused = await outcome(issue({ userId: linkSession.userId, totpCode: code0 }, ctx));
const twoFactor = await outcome(issue({ userId: linkSession.userId, totpCode: code1 }, ctx));
const enrollAgain = await outcome(enroll({ userId: linkSession.userId }, ctx));
const storedSecret = db.prepare("SELECT secret FROM blok_auth_totp").get().secret;
const noKey = await outcome(issue({ userId: linkSession.userId, totpCode: "123456" }, { ...ctx, connections: { jwt: ctx.connections.jwt } }));

// Recovery codes: one signs in once in place of a code; new ones replace the old; one turns TOTP off.
const [rc0, rc1] = confirmed.recoveryCodes;
const byRecovery = await outcome(issue({ userId: linkSession.userId, totpCode: rc0.toUpperCase() }, ctx));
const recoveryAgain = await outcome(issue({ userId: linkSession.userId, totpCode: rc0 }, ctx));
const fresh = await recoveryCodes({ userId: linkSession.userId, code: rc1 }, ctx);
const oldCode = await outcome(issue({ userId: linkSession.userId, totpCode: confirmed.recoveryCodes[2] }, ctx));
const off = await disable({ userId: linkSession.userId, code: fresh.recoveryCodes[0] }, ctx);
const afterOff = await outcome(issue({ userId: linkSession.userId }, ctx));
const leftovers = db.prepare("SELECT COUNT(*) AS n FROM blok_auth_recovery_codes").get().n;

const stored = JSON.stringify(db.prepare("SELECT * FROM blok_auth_codes").all()) +
  JSON.stringify(db.prepare("SELECT * FROM blok_auth_magic_links").all()) +
  JSON.stringify(db.prepare("SELECT * FROM blok_auth_api_keys").all());
const users = db.prepare("SELECT email, password_hash FROM blok_auth_users ORDER BY email").all();
const part = (token, i) => JSON.parse(Buffer.from(token.split(".")[i], "base64url"));
console.log(JSON.stringify({
  sent: { ...sent, secret: sent.secret.length }, wrong, verified, replayed, codeSession, renewed, noPassword,
  linkAgain, linkSession, key: { ...key, apiKey: undefined }, keyShape: /^bk_[0-9a-f]{12}_/.test(key.apiKey), owner, revoked,
  confirmed, needsCode, reused, twoFactor: typeof twoFactor === "string" ? twoFactor : twoFactor.expiresIn, enrollAgain,
  secretAtRest: { kid: storedSecret.split(".")[0], plain: storedSecret.includes(totp.secret) }, noKey,
  byRecovery: typeof byRecovery === "string" ? byRecovery : byRecovery.expiresIn, recoveryAgain, fresh: fresh.recoveryCodes.length,
  oldCode, off, afterOff: typeof afterOff === "string" ? afterOff : afterOff.expiresIn, leftovers,
  storesSecrets: [sent.secret, link.token, key.apiKey].some((s) => stored.includes(s)), users,
  header: part(codeSession.token, 0), claims: part(codeSession.token, 1),
}));
"#;

#[test]
fn sign_in_modes_end_in_the_session_issue_session_opens() {
    if node_major().is_none_or(|major| major < 22) {
        eprintln!("skipped: Node.js 22+ (node:sqlite) is not on PATH");
        return;
    }
    let dir = std::env::temp_dir().join(format!("blok-auth-modes-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let out = run_driver("sql", &dir, MODES_DRIVER);
    let _ = std::fs::remove_dir_all(&dir);

    check_code_and_link(&out);
    check_keys_and_totp(&out);
}

fn check_code_and_link(out: &Value) {
    assert_eq!(out["sent"]["secret"], 6);
    assert_eq!(out["sent"]["email"], "ana@example.com");
    assert_eq!(out["wrong"], "invalid_code");
    assert_eq!(out["verified"]["email"], "ana@example.com");
    assert_eq!(out["replayed"], "invalid_code");
    let session = &out["codeSession"];
    assert_eq!(session["expiresIn"], 900);
    assert_eq!(out["renewed"]["userId"], session["userId"]);
    assert_eq!(out["noPassword"], "invalid_credentials");
    assert_eq!(
        out["header"]["kid"], KID,
        "the same kid as verify-credentials"
    );
    assert_eq!(out["claims"]["sub"], session["userId"]);
    assert_eq!(out["claims"]["email"], "ana@example.com");
    assert_eq!(out["linkAgain"], "invalid_link");
    for user in out["users"].as_array().unwrap() {
        assert_eq!(user["password_hash"], "!", "{user}");
    }
}

fn check_keys_and_totp(out: &Value) {
    let session = &out["codeSession"];
    assert_eq!(out["keyShape"], true);
    assert_eq!(out["owner"]["userId"], session["userId"]);
    assert_eq!(out["owner"]["scopes"], serde_json::json!(["deploy"]));
    assert_eq!(out["revoked"], "invalid_api_key");
    assert_eq!(out["confirmed"]["confirmedNow"], true);
    assert_eq!(out["needsCode"], "totp_required");
    assert_eq!(out["reused"], "invalid_totp");
    assert_eq!(out["twoFactor"], 900);
    assert_eq!(out["enrollAgain"], "totp_already_enabled");
    assert_eq!(out["storesSecrets"], false);
    check_recovery_and_secret(out);
}

/// Auth 3.1: recovery codes, the secret sealed at rest, and turning TOTP off.
fn check_recovery_and_secret(out: &Value) {
    assert_eq!(
        out["confirmed"]["recoveryCodes"].as_array().unwrap().len(),
        10
    );
    assert_eq!(
        out["secretAtRest"],
        serde_json::json!({ "kid": "t1", "plain": false })
    );
    assert!(
        out["noKey"].as_str().unwrap().contains("totp-key"),
        "{}",
        out["noKey"]
    );
    assert_eq!(out["byRecovery"], 900);
    assert_eq!(out["recoveryAgain"], "invalid_totp");
    assert_eq!(out["fresh"], 10);
    assert_eq!(out["oldCode"], "invalid_totp");
    assert_eq!(out["off"]["enabled"], false);
    assert_eq!(out["afterOff"], 900, "two-factor off: no code needed");
    assert_eq!(out["leftovers"], 0);
}
