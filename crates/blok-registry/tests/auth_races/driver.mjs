// A session that ended stays ended (BLOK-753, BLOK-755): the block's real handlers, on two connections.
// Use: node driver.mjs <ejected block> <sqlite|postgres> [postgres url]; prints { cases, failures }.
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { open, startAndSettle, step } from "./db.mjs";

const [, , dir, kind, url] = process.argv;
const load = async (name) => (await import(`${dir}/nodes/v1/auth/${name}/${name}.mjs`)).default;
const [issue, login, refresh, keyCreate, challenge, token, revoke, logout, authorize, approve] = await Promise.all(
  [
    "issue-session", "verify-credentials", "refresh", "api-key-create", "totp-challenge", "oauth-token", "oauth-revoke", "oauth-logout",
    "oauth-authorize", "oauth-device-approve",
  ].map(load),
);
const lib = await import(`${dir}/nodes/v1/auth/lib/lib.mjs`);
const migrations = ["blok_auth", "blok_auth_3", "blok_auth_3_1", "blok_auth_3_2", "blok_auth_3_3", "blok_auth_3_4", "blok_auth_3_5"]
  .map((name) => readFileSync(`${dir}/migrations/${name}.sql`, "utf8"));
const { connections: [one, two], done } = await open(kind, { file: `${dir}/races.sqlite`, url, migrations });

const NOW = 1_800_000_000;
const LATER = NOW + 30 * 86400;
const PASSWORD = "somebody-elses";
const sha256 = (text) => createHash("sha256").update(text).digest("hex");
const verifier = "v".repeat(43);
const at = (seconds) => ({ now: seconds * 1000, connections: { jwt: { secret: "s".repeat(32) }, oauth: { issuer: "https://id.example", secret: "0".repeat(64) } } });
const REFUSED = { refresh: ["invalid_refresh_token"], token: ["invalid_grant"] };
const DEVICE = "urn:ietf:params:oauth:grant-type:device_code";

// One password sign-up nobody proved: its hash is made once, since scrypt is slow on purpose.
let passwordHash;
async function reset() {
  for (const table of ["users", "refresh_tokens", "unproven_emails", "api_keys", "totp", "recovery_codes", "passkeys"]) await one.query(`DELETE FROM blok_auth_${table}`);
  for (const table of ["clients", "codes", "devices", "refresh_tokens"]) await one.query(`DELETE FROM blok_oauth_${table}`);
  if (!passwordHash) {
    await step(one, login, { email: "ana@example.com", password: PASSWORD, allowSignup: true }, at(NOW));
    passwordHash = (await one.query("SELECT password_hash FROM blok_auth_users")).rows[0].password_hash;
    return reset();
  }
  const add = (sql, ...params) => one.query(sql, params);
  await add("INSERT INTO blok_auth_users (id, email, password_hash, adapter, created_at) VALUES ('usr_a', 'ana@example.com', $1, 'sql', 'x')", passwordHash);
  await add("INSERT INTO blok_auth_unproven_emails (user_id, created_at) VALUES ('usr_a', 0)");
  await add("INSERT INTO blok_auth_refresh_tokens (token_hash, family_id, user_id, expires_at, created_at) VALUES ($1, 'fam', 'usr_a', $2, 0)", sha256("rt_live"), LATER);
  await add(
    "INSERT INTO blok_oauth_clients (client_id, name, auth_method, redirect_uris, post_logout_redirect_uris, grant_types, first_party, created_at) VALUES ('web', 'Web', 'none', '[\"https://app.example/cb\"]', '[]', $1, 1, 0)",
    JSON.stringify(["authorization_code", "refresh_token", DEVICE]),
  );
  await add("INSERT INTO blok_oauth_codes (code_hash, client_id, user_id, redirect_uri, code_challenge, scope, auth_time, expires_at, created_at) VALUES ($1, 'web', 'usr_a', 'https://app.example/cb', $2, 'openid', 0, $3, 0)",
    sha256("ac_live"), createHash("sha256").update(verifier).digest("base64url"), LATER);
  await add("INSERT INTO blok_oauth_codes (code_hash, client_id, user_id, redirect_uri, code_challenge, scope, auth_time, expires_at, used_at, created_at) VALUES ($1, 'web', 'usr_a', 'https://app.example/cb', 'x', 'openid', 0, $2, 0, 0)",
    sha256("ac_used"), LATER);
  await add("INSERT INTO blok_oauth_devices (device_code_hash, user_code, client_id, scope, status, user_id, auth_time, expires_at, created_at) VALUES ($1, 'BCDF-GHJK', 'web', 'openid', 'approved', 'usr_a', 0, $2, 0)", sha256("dc_live"), LATER);
  await add("INSERT INTO blok_oauth_devices (device_code_hash, user_code, client_id, scope, status, expires_at, created_at) VALUES ($1, 'LMNP-QRST', 'web', 'openid', 'pending', $2, 0)", sha256("dc_asks"), LATER);
  await add("INSERT INTO blok_auth_passkeys (credential_id, user_id, public_key, algorithm, sign_count, transports, name, backed_up, created_at) VALUES ('pk', 'usr_a', 'x', -7, 0, '', 'k', 0, 0)");
  await add("INSERT INTO blok_oauth_refresh_tokens (token_hash, family_id, client_id, user_id, scope, auth_time, code_hash, expires_at, created_at) VALUES ($1, 'ofam', 'web', 'usr_a', 'openid', 0, $2, $3, 0)",
    sha256("ort_live"), sha256("ac_used"), LATER);
}

// ---- What ends a session: the block's own ways, and the statements apps write ----

const statements = (...list) => async (conn) => {
  await conn.begin();
  for (const [sql, ...params] of list) await conn.query(sql, params);
  await conn.query("COMMIT");
};
const asStep = (node, input, keeps) => (conn) => step(conn, node, input, { ...at(NOW), keeps });
const EVERYWHERE = "UPDATE blok_auth_refresh_tokens SET revoked_at = $1 WHERE user_id = 'usr_a' AND revoked_at IS NULL";
const claim = asStep(issue, { email: "ana@example.com" });
const passwordChange = statements(["UPDATE blok_auth_users SET password_hash = 'scrypt$new$00' WHERE id = 'usr_a'"], [EVERYWHERE, NOW]);
const SESSION_ENDS = {
  "the e-mail is proved": claim,
  "sign out everywhere": statements([EVERYWHERE, NOW]),
  "sign out one session": statements(["UPDATE blok_auth_refresh_tokens SET revoked_at = $1 WHERE family_id = 'fam' AND revoked_at IS NULL", NOW]),
  "sign out, unspent tokens only": statements([`${EVERYWHERE} AND used_at IS NULL`, NOW]),
  "sign out by deleting": statements(["DELETE FROM blok_auth_refresh_tokens WHERE user_id = 'usr_a'"]),
  "the password changes": passwordChange,
};
const GRANT_ENDS = {
  "the e-mail is proved": claim,
  "the client revokes": asStep(revoke, { clientId: "web", token: "ort_live" }),
  "the client signs out": asStep(logout, { clientId: "web", subject: "usr_a" }),
  "its code is used again": asStep(token, { grantType: "authorization_code", clientId: "web", code: "ac_used", codeVerifier: verifier, redirectUri: "https://app.example/cb" }, REFUSED.token),
};

// ---- What must not outlive it ----

const live = async (from) => Number((await one.query(`SELECT COUNT(*) AS n FROM ${from}`)).rows[0].n);
const renews = async (node, input, keeps) => (await step(one, node, input, { ...at(NOW + 60), keeps })).output !== undefined;
const sessionAlive = async (out) => out?.refreshToken !== undefined && renews(refresh, { refreshToken: out.refreshToken }, REFUSED.refresh);
const oauth = (input) => ({ clientId: "web", ...input });
const grantAlive = async (out) =>
  out?.refresh_token !== undefined && renews(token, oauth({ grantType: "refresh_token", refreshToken: out.refresh_token }), REFUSED.token);

const asksCode = (sessionId) => ({
  responseType: "code", clientId: "web", redirectUri: "https://app.example/cb", scope: "openid", nonce: "asked", subject: "usr_a", sessionId,
  codeChallenge: createHash("sha256").update(verifier).digest("base64url"), codeChallengeMethod: "S256",
});
const approves = (sessionId) => ({ userCode: "LMNP-QRST", decision: "approve", subject: "usr_a", sessionId });

const RACES = [
  {
    name: "a code is asked for", node: authorize, input: asksCode("fam"), ends: { "the e-mail is proved": claim },
    alive: async () => (await live("blok_oauth_codes WHERE nonce = 'asked'")) > 0,
  },
  {
    name: "a device is approved", node: approve, input: approves("fam"), ends: { "the e-mail is proved": claim },
    alive: async () => (await live("blok_oauth_devices WHERE user_code = 'LMNP-QRST' AND status = 'approved'")) > 0,
  },
  {
    name: "a checked passkey signs in", node: issue, input: { userId: "usr_a", credentialId: "pk" }, alive: sessionAlive,
    ends: { "the e-mail is proved": claim, "the passkey is deleted": statements(["DELETE FROM blok_auth_passkeys WHERE credential_id = 'pk'"], [EVERYWHERE, NOW]) },
  },
  { name: "a session is renewed", node: refresh, input: { refreshToken: "rt_live" }, keeps: REFUSED.refresh, ends: SESSION_ENDS, alive: sessionAlive, loose: true },
  { name: "a client's token is renewed", node: token, input: oauth({ grantType: "refresh_token", refreshToken: "ort_live" }), keeps: REFUSED.token, ends: GRANT_ENDS, alive: grantAlive, loose: true },
  {
    name: "a client's code is exchanged", node: token, keeps: REFUSED.token, ends: { "the e-mail is proved": claim }, alive: grantAlive,
    input: oauth({ grantType: "authorization_code", code: "ac_live", codeVerifier: verifier, redirectUri: "https://app.example/cb" }),
  },
  { name: "a device's code is exchanged", node: token, input: oauth({ grantType: DEVICE, deviceCode: "dc_live" }), keeps: REFUSED.token, ends: { "the e-mail is proved": claim }, alive: grantAlive },
  {
    name: "the old password signs in", node: login, input: { email: "ana@example.com", password: PASSWORD }, alive: sessionAlive,
    ends: { "the e-mail is proved": claim, "the password changes": passwordChange },
  },
  {
    name: "an API key is made", node: keyCreate, input: { userId: "usr_a", name: "k" }, ends: { "the e-mail is proved": claim },
    alive: async () => (await live("blok_auth_api_keys WHERE revoked_at IS NULL")) > 0,
  },
];

const failures = [];
let cases = 0;
const check = (ok, what) => {
  cases += 1;
  if (!ok) failures.push(what);
};

/** One case; answers how many queries it made. */
async function runRace(race, endName, cut, loose) {
  await reset();
  const end = () => race.ends[endName](two);
  let ending;
  const pause = async (n) => {
    if (n === cut) ending = await startAndSettle(two, end);
  };
  const what = `${race.name} | ${endName} | ${loose ? "each list alone" : "one step"} | point ${cut}`;
  try {
    const got = await step(one, race.node, race.input, { ...at(NOW), keeps: race.keeps, loose, pause });
    ending ??= await startAndSettle(two, end);
    await ending.promise;
    check(!(await race.alive(got.output)), `${what}: still alive`);
    return got.lists;
  } catch (err) {
    check(false, `${what}: ${err.message}`);
    await ending?.promise.catch(() => {});
    return cut + 1;
  }
}

async function races() {
  for (const race of RACES) {
    for (const endName of Object.keys(race.ends)) {
      for (const loose of race.loose ? [false, true] : [false]) {
        for (let cut = 0, last = 1; cut <= last; cut += 1) last = Math.max(last, await runRace(race, endName, cut, loose));
      }
    }
  }
}

/** An authenticator or the claim of the e-mail, never both. */
async function authenticatorRace() {
  const secret = lib.newTotpSecret();
  const end = () => claim(two);
  for (let cut = 0; cut <= 7; cut += 1) {
    await reset();
    await one.query("INSERT INTO blok_auth_totp (user_id, secret, created_at) VALUES ('usr_a', $1, 0)", [secret]);
    let ending;
    const pause = async (n) => {
      if (n === cut) ending = await startAndSettle(two, end);
    };
    await step(one, challenge, { userId: "usr_a", code: lib.totpAt(secret, Math.floor(NOW / 30)) }, { ...at(NOW), pause });
    ending ??= await startAndSettle(two, end);
    await ending.promise;
    const confirmed = await live("blok_auth_totp WHERE confirmed_at IS NOT NULL");
    const claimed = await live("blok_auth_unproven_emails WHERE claimed_at IS NOT NULL");
    check(confirmed + claimed === 1, `an authenticator is confirmed | point ${cut}: confirmed ${confirmed}, claimed ${claimed}`);
  }
}

/** A passkey and the e-mail given together, as the e-mail is proved elsewhere: both steps end. */
async function passkeyWithEmail() {
  const input = { userId: "usr_a", email: "ana@example.com", credentialId: "pk" };
  const end = () => claim(two);
  for (let cut = 0, last = 1; cut <= last; cut += 1) {
    await reset();
    let ending;
    const pause = async (n) => {
      if (n === cut) ending = await startAndSettle(two, end);
    };
    const mine = await step(one, issue, input, { ...at(NOW), pause }).catch((err) => ({ failed: err.message, lists: cut + 1 }));
    last = Math.max(last, mine.lists);
    ending ??= await startAndSettle(two, end);
    const other = await ending.promise.catch((err) => ({ failed: err.message }));
    const ended = (mine.output || mine.error === "unknown_user") && other.output;
    check(Boolean(ended), `a passkey with the e-mail | point ${cut}: ${mine.failed ?? mine.error ?? "ok"}, ${other.failed ?? other.error ?? "ok"}`);
  }
}

/** What must keep working: a chain of renewals, two at once, and a stolen token's replay. */
async function everyday(name, node, input, tokenOf, first, keeps) {
  const run = (conn, presented, seconds, pause) => step(conn, node, input(presented), { ...at(seconds), keeps, pause });
  await reset();
  let presented = first;
  for (let n = 0; n < 3; n += 1) {
    const got = await run(one, presented, NOW + n);
    check(got.output !== undefined && tokenOf(got.output) !== presented, `${name}: renewal ${n} in a row`);
    presented = got.output ? tokenOf(got.output) : presented;
  }
  for (let cut = 0, last = 1; cut <= last; cut += 1) {
    await reset();
    const end = () => run(two, first, NOW);
    let other;
    const pause = async (n) => {
      if (n === cut) other = await startAndSettle(two, end);
    };
    const mine = await run(one, first, NOW, pause);
    last = Math.max(last, mine.lists);
    other ??= await startAndSettle(two, end);
    const won = [mine, await other.promise].filter((r) => r.output);
    check(won.length === 1, `${name}: two at once, point ${cut}: ${won.length} renewed`);
    const next = won.length > 0 && (await run(one, tokenOf(won[0].output), NOW + 1));
    check(next.output !== undefined, `${name}: two at once, point ${cut}: the session goes on`);
  }
  await reset();
  const stolen = await run(one, first, NOW);
  check((await run(one, first, NOW + 11)).error === keeps[0], `${name}: a replay is refused`);
  check((await run(one, tokenOf(stolen.output), NOW + 12)).error === keeps[0], `${name}: a replay ends the session`);
}

const sidOf = (session) => JSON.parse(Buffer.from(session.token.split(".")[1], "base64url")).sid;

/** Once the e-mail is proved, only the sessions opened since then are served. */
async function tokensFromBefore() {
  const LAST = 15 * 60 + 300 - 1; // BLOK_JWT_LEEWAY_SECONDS is 300 at most.
  const outcome = async (sessionId, seconds) => (await step(one, authorize, asksCode(sessionId), at(NOW + seconds))).output.outcome;
  const approval = async (sessionId, seconds) => {
    const got = await step(one, approve, approves(sessionId), at(NOW + seconds));
    return got.error ?? got.output.status;
  };
  await reset();
  const before = (await step(one, login, { email: "ana@example.com", password: PASSWORD }, at(NOW))).output;
  check((await outcome(sidOf(before), 0)) === "code", "before the proof, the session gets a code");
  const owner = (await step(one, issue, { email: "ana@example.com" }, at(NOW))).output;
  for (const seconds of [0, 1, 15 * 60, LAST]) {
    const when = `${seconds} s after the proof`;
    for (const [who, sid] of [["an old token", sidOf(before)], ["a token with no session", undefined], ["a session nobody has", "nope"]]) {
      check((await outcome(sid, seconds)) === "login", `${when}, ${who} gets no code`);
      check((await approval(sid, seconds)) === "unauthenticated", `${when}, ${who} approves no device`);
    }
    const key = await step(one, keyCreate, { userId: "usr_a", name: "k" }, at(NOW + seconds));
    check(key.error === "invalid_input", `${when}, no API key is made`);
    check((await outcome(sidOf(owner), seconds)) === "code", `${when}, the owner gets a code`);
  }
  const renewed = (await step(one, refresh, { refreshToken: owner.refreshToken }, at(NOW + 5))).output;
  check(sidOf(renewed) !== undefined && sidOf(renewed) === sidOf(owner), "a renewed session keeps its id");
  check((await outcome(sidOf(renewed), 6)) === "code", "the owner gets a code after a renewal");
  check((await approval(sidOf(renewed), 6)) === "approved", "the owner approves a device");
  const again = (await step(one, issue, { email: "ana@example.com" }, at(NOW + 7))).output;
  check((await outcome(sidOf(again), 8)) === "code", "another sign-in of the owner gets a code");
  check((await outcome(undefined, LAST + 1)) === "code", "when no old token is left, one with no session id gets a code");
  await one.query("DELETE FROM blok_auth_unproven_emails");
  check((await outcome(undefined, 0)) === "code", "an account with nothing to prove is served as before");
}

/** A session with a token already ended is over. */
async function alreadyMissed() {
  await reset();
  await one.query("INSERT INTO blok_auth_refresh_tokens (token_hash, family_id, user_id, expires_at, used_at, revoked_at, created_at) VALUES ('old', 'fam', 'usr_a', $1, 1, 1, 0)", [LATER]);
  await one.query("INSERT INTO blok_oauth_refresh_tokens (token_hash, family_id, client_id, user_id, scope, auth_time, expires_at, used_at, revoked_at, created_at) VALUES ('old', 'ofam', 'web', 'usr_a', 'openid', 0, $1, 1, 1, 0)", [LATER]);
  check(!(await sessionAlive({ refreshToken: "rt_live" })), "a session an earlier cut missed is over");
  check(!(await grantAlive({ refresh_token: "ort_live" })), "a client's session an earlier cut missed is over");
}

try {
  await races();
  await authenticatorRace();
  await passkeyWithEmail();
  await everyday("a session", refresh, (refreshToken) => ({ refreshToken }), (o) => o.refreshToken, "rt_live", REFUSED.refresh);
  await everyday("a client's token", token, (refreshToken) => oauth({ grantType: "refresh_token", refreshToken }), (o) => o.refresh_token, "ort_live", REFUSED.token);
  await alreadyMissed();
  await tokensFromBefore();
} finally {
  await done();
}
console.log(JSON.stringify({ cases, failures }));
