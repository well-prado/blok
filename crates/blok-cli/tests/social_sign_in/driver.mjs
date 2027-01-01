// Signs people in with Google, GitHub and Apple in a real app under `blokctl dev`, against stand-ins of
// them: `node driver.mjs <blokctl> <app folder>`. The app has @blok/auth --with social,totp and the
// mails it sends in .mail (one JSON a line). With BLOK_SOCIAL_DB, a Postgres URL, it runs there.
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { createServer } from "node:net";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { apple, browser, fakeProviders, formOf, given } from "./providers.mjs";

const [, , blokctl, dir] = process.argv;
const SECRET = "client-secret-never-shown";
const freePort = () => new Promise((done) => {
  const s = createServer().listen(0, "127.0.0.1", () => { const { port } = s.address(); s.close(() => done(port)); });
});
const port = await freePort();
const app = `http://127.0.0.1:${port}`;
const PUBLIC = "https://shop.example";
const fake = await fakeProviders({ clientId: "client-1", clientSecret: SECRET, redirectUris: () => [app, PUBLIC].flatMap((at) => ["google", "github", "apple"].map((p) => `${at}/auth/social/${p}/callback`)) });

mkdirSync(join(dir, "workflows/v1/probe/me"), { recursive: true });
mkdirSync(join(dir, "nodes/v1/probe/mail"), { recursive: true });
writeFileSync(join(dir, "nodes/v1/probe/mail/mail.contract.json"), JSON.stringify({ id: "probe/mail@1", description: "Keeps the mails the test reads.", input: { type: "object" }, output: { type: "object", additionalProperties: false, properties: {} }, errors: [], effects: ["http"], reuse: { checked: ["mail/send@1"], why: "A test reads it." } }));
writeFileSync(join(dir, "nodes/v1/probe/mail/mail.mjs"), `import { appendFileSync } from "node:fs";\nexport default async (input) => { appendFileSync(${JSON.stringify(join(dir, ".mail"))}, JSON.stringify(input) + "\\n"); return {}; };\n`);
const deliver = join(dir, "workflows/v1/auth/deliver-code/deliver-code.json");
const wf = JSON.parse(readFileSync(deliver, "utf8"));
if (!wf.steps.some((s) => s.name === "send")) wf.steps.push({ name: "send", node: "probe/mail@1", inputs: { to: "${request.body.email}", code: "${request.body.secret}" } });
writeFileSync(deliver, JSON.stringify(wf, null, 2));
const fields = { "google.clientId": "client-1", "google.clientSecret": SECRET, "google.baseUrl": `${fake.base}/google`, "github.clientId": "client-1", "github.clientSecret": SECRET, "github.baseUrl": `${fake.base}/github`, "apple.baseUrl": `${fake.base}/apple`, ...Object.fromEntries(Object.entries(apple).map(([k, v]) => [`apple.${k}`, v])) };
writeFileSync(join(dir, ".blok/connections.secret.json"), JSON.stringify({ connections: { social: { provider: "social", fields } } }));

const PG = process.env.BLOK_SOCIAL_DB;
let log = "";
const servers = [];
/** The app at `at`, with `more` in its environment. */
async function serve(at, more = {}) {
  const env = { ...process.env, ...more };
  if (!more.BLOK_PUBLIC_URL) delete env.BLOK_PUBLIC_URL;
  const dev = spawn(blokctl, ["dev", "--port", String(at), ...(PG ? ["--db", PG] : [])], { cwd: dir, env });
  servers.push(dev);
  for (const out of [dev.stdout, dev.stderr]) out.on("data", (d) => (log += d));
  for (let i = 0; !(await fetch(`http://127.0.0.1:${at}/health`).then((r) => r.ok, () => false)); i += 1) {
    if (i > 150) throw new Error(`the app did not start:\n${log}`);
    await new Promise((r) => setTimeout(r, 200));
  }
}
/** One statement on the app's database; answers its rows as text, one line each. */
function sql(text) {
  if (PG) return execFileSync("psql", [PG, "-qAtc", text]).toString().trim();
  const db = new DatabaseSync(join(dir, ".blok/dev.sqlite"));
  try {
    // The app under test writes to this file at the same time: wait for it, as the app itself does.
    db.exec("PRAGMA busy_timeout = 5000");
    return db.prepare(text).all().map((row) => Object.values(row).join("|")).join("\n");
  } finally {
    db.close();
  }
}
/** All the database holds, as text. */
function stored() {
  if (PG) return execFileSync("pg_dump", ["--data-only", "--inserts", PG], { maxBuffer: 1 << 28 }).toString();
  return ["dev.sqlite", "dev.sqlite-wal"].map((f) => join(dir, ".blok", f)).filter((f) => existsSync(f)).map((f) => readFileSync(f).toString("latin1")).join("");
}
const mails = () => (existsSync(join(dir, ".mail")) ? readFileSync(join(dir, ".mail"), "utf8").trim().split("\n").filter(Boolean).map((l) => JSON.parse(l)) : []);
const start = (p, back = "/auth/me") => `${app}/auth/social/${p}/start?returnTo=${encodeURIComponent(back)}`;
const me = (page) => JSON.parse(page.text);
const github = (id, email, verified = true) => ({ id, login: `u${id}`, emails: email ? [{ email, primary: true, verified }] : null });
const done = [];
const failed = [];
const test = async (name, run) => {
  try { await run(); done.push(name); } catch (err) { failed.push(`${name}\n${err.stack}`); }
};
const identities = (subject) => Number(sql(`SELECT COUNT(*) AS n FROM blok_auth_identities WHERE subject = '${subject}'`));
const users = (email) => Number(sql(`SELECT COUNT(*) AS n FROM blok_auth_users WHERE email = '${email}'`));
/** Signs `b` in up to the page that asks for the code; answers it with the code of the mail. */
const held = async (b, provider) => {
  const page = await b.open(start(provider));
  assert.equal(page.url, `${app}/auth/social/confirm`, page.text);
  return { page, ...mails().at(-1) };
};
const confirm = (b, code, headers) => b.post(`${app}/auth/social/confirm`, { code }, headers);

try {
  await serve(port);
  let ana;
  await test("Google: from the button to a page that needs a session", async () => {
    fake.who.google = { sub: "g-ana", email: "ana@gmail.com", email_verified: true };
    const b = browser();
    const page = await b.visit(`${app}/auth/social?returnTo=/auth/me`);
    assert.match(page.text, /Continue with Google[\s\S]*Continue with GitHub[\s\S]*Continue with Apple/);
    assert.ok(!page.text.includes("Test sign-in"));
    const href = /href="(\/auth\/social\/google[^"]+)"/.exec(page.text)[1];
    const end = await b.open(`${app}${href}`);
    assert.equal(end.status, 200, end.text);
    ana = me(end);
  });
  await test("GitHub: a new person proves the e-mail first; the second sign-in is the same user", async () => {
    fake.who.github = github(11, "rui@example.com");
    const b = browser();
    const { code, to } = await held(b, "github");
    assert.equal(to, "rui@example.com");
    assert.deepEqual([users("rui@example.com"), identities("11")], [0, 0], "nothing is made before the code");
    const joined = await confirm(b, code);
    assert.equal(joined.location, `${app}/auth/me`, joined.text);
    const first = me(await b.visit(joined.location));
    fake.who.github = github(11, "moved@example.com");
    assert.deepEqual(me(await browser().open(start("github"))), first);
  });
  await test("an e-mail somebody here has: a code sent there joins the two accounts", async () => {
    fake.who.github = github(666, "ana@gmail.com");
    const b = browser();
    const { page, to, code } = await held(b, "github");
    assert.equal(b.cookie(app, "blok_session"), undefined);
    assert.equal(to, "ana@gmail.com");
    assert.ok(!page.text.includes(code));
    const no = await confirm(b, code === "000000" ? "111111" : "000000");
    assert.equal(no.location, `${app}/auth/social/confirm?error=invalid_code`, no.text);
    assert.match((await b.visit(no.location)).text, /code is wrong or expired/);
    assert.equal((await b.visit(`${app}/auth/me`)).status, 401);
    assert.equal((await confirm(browser(), code)).location, `${app}/auth/social?error=invalid_state`);
    const joined = await confirm(b, code);
    assert.equal(joined.location, `${app}/auth/me`, joined.text);
    assert.deepEqual(me(await b.visit(joined.location)), ana);
    assert.deepEqual(me(await browser().open(start("github"))), ana);
  });
  await test("the page of the code names the provider, the account and the e-mail", async () => {
    fake.who.github = github(21, "page@example.com");
    const { page } = await held(browser(), "github");
    for (const named of ["GitHub", "u21", "page@example.com"]) assert.ok(page.text.includes(named), `${named} is not in the page`);
  });
  await test("a code ends the sign-in it was sent for, and no other", async () => {
    const [one, two] = [browser(), browser()];
    fake.who.github = github(31, "ana@gmail.com");
    await held(one, "github");
    fake.who.github = github(32, "ana@gmail.com");
    const { code } = await held(two, "github");
    await confirm(one, code);
    assert.equal(one.cookie(app, "blok_session"), undefined);
    assert.deepEqual([identities("31"), identities("32")], [0, 0]);
  });
  await test("a sign-in cookie that comes twice is refused", async () => {
    fake.who.github = github(41, "twice@example.com");
    const b = browser();
    const { code } = await held(b, "github");
    const mine = b.cookie(app, "blok_social_pending");
    const said = await browser().post(`${app}/auth/social/confirm`, { code }, { cookie: `blok_social_pending=${mine}; blok_social_pending=${mine}` });
    assert.equal(said.location, `${app}/auth/social?error=invalid_state`, said.text);
    assert.equal(identities("41"), 0);
    const out = await b.visit(start("google"));
    const state = new URL(out.location).searchParams.get("state");
    const back = await b.visit(out.location);
    const at = await browser().visit(back.location, { headers: { cookie: `blok_social_state=${state}; blok_social_state=${state}` } });
    assert.equal(at.location, `${app}/auth/social?error=invalid_state`);
  });
  await test("GitHub with no e-mail: the person types one and proves it", async () => {
    fake.who.github = github(12, null);
    const b = browser();
    const page = await b.open(start("github"));
    assert.equal(page.url, `${app}/auth/social/email`);
    const sent = await b.post(`${app}/auth/social/email`, { email: "quiet@example.com" });
    assert.equal(sent.location, `${app}/auth/social/confirm`, sent.text);
    const { to, code } = mails().at(-1);
    assert.equal(to, "quiet@example.com");
    const joined = await confirm(b, code);
    assert.equal(joined.location, `${app}/auth/me`, joined.text);
    assert.equal((await b.visit(joined.location)).status, 200);
  });
  await test("the way back never leaves the site", async () => {
    for (const back of ["https://evil.example/", "//evil.example/", "/\\evil.example"]) {
      const at = await browser().visit(start("google", back));
      assert.equal(at.location, `${app}/auth/social?error=invalid_input`, back);
    }
    const before = fake.seen.refused.length;
    const at = await browser().visit(start("google"), { headers: { "x-forwarded-host": "evil.example" } });
    assert.ok(new URL(at.location).searchParams.get("redirect_uri").startsWith(app));
    assert.equal(fake.seen.refused.length, before);
  });
  await test("a callback in another browser, twice, at the other provider or refused opens nothing", async () => {
    const b = browser();
    const out = await b.visit(start("google"));
    const back = await b.visit(out.location);
    const trades = fake.seen.trades;
    const thief = await browser().visit(back.location);
    assert.equal(thief.location, `${app}/auth/social?error=invalid_state`);
    const crossed = await b.visit(back.location.replace("/google/", "/github/"));
    assert.equal(crossed.location, `${app}/auth/social?error=invalid_state`);
    assert.equal(fake.seen.trades, trades, "no code was traded for them");
    const good = await b.visit(back.location);
    assert.equal(good.location, `${app}/auth/me`);
    b.set(app, "blok_social_state", new URL(back.location).searchParams.get("state"));
    assert.equal((await b.visit(back.location)).location, `${app}/auth/social?error=invalid_state`);
    const no = browser();
    const state = new URL((await no.visit(start("google"))).location).searchParams.get("state");
    const said = await no.open(`${app}/auth/social/google/callback?error=access_denied&state=${state}`);
    assert.match(said.text, /canceled or refused/);
  });
  /** Goes to Apple and sends its form back, without the cookies a browser keeps from another site's post. */
  const fromApple = async (b, url = start("apple")) => {
    const page = await b.open(url);
    const { action, fields, headers } = formOf(page);
    return { action, fields, headers, back: await browser().post(action, fields, headers) };
  };
  await test("Apple: a hidden address comes in at once, and the second sign-in, with no e-mail, is the same user", async () => {
    fake.who.apple = { sub: "a-eva", email: "x1@privaterelay.appleid.com", email_verified: "true", is_private_email: "true" };
    const b = browser();
    const { back } = await fromApple(b);
    assert.equal(new URL(back.location).pathname, "/auth/social/apple/callback", back.text);
    const end = await b.open(back.location);
    assert.equal(end.status, 200, end.text);
    const eva = me(end);
    fake.who.apple = { sub: "a-eva" };
    const again = browser();
    assert.deepEqual(me(await again.open((await fromApple(again)).back.location)), eva);
  });
  await test("Apple: an address of somebody else's mail is proved with a code", async () => {
    fake.who.apple = { sub: "a-gil", email: "gil@example.com", email_verified: true };
    const b = browser();
    const page = await b.open((await fromApple(b)).back.location);
    assert.equal(page.url, `${app}/auth/social/confirm`, page.text);
    for (const named of ["Apple", "gil@example.com"]) assert.ok(page.text.includes(named), named);
    assert.equal(identities("a-gil"), 0);
    const joined = await confirm(b, mails().at(-1).code);
    assert.equal(joined.location, `${app}/auth/me`, joined.text);
    assert.equal(identities("a-gil"), 1);
  });
  await test("Apple's answer in another browser, forged or refused opens nothing", async () => {
    fake.who.apple = { sub: "a-thief", email: "thief@icloud.com", email_verified: true };
    const mine = browser();
    const { action, fields, headers, back } = await fromApple(mine);
    const trades = fake.seen.trades;
    const other = await browser().visit(back.location);
    assert.equal(other.location, `${app}/auth/social?error=invalid_state`, `${other.status} ${other.text}`);
    assert.equal(fake.seen.trades, trades);
    const odd = await browser().post(action, { state: "s&error=x#", code: "https://evil.example/?a=b" }, headers);
    const at = new URL(odd.location);
    assert.deepEqual([at.origin, at.pathname, at.searchParams.get("code"), at.searchParams.get("error")], [app, "/auth/social/apple/callback", "https://evil.example/?a=b", null]);
    const long = await browser().post(action, { ...fields, code: "c".repeat(5000) }, headers);
    assert.equal(long.location, `${app}/auth/social?error=social_refused`);
    const no = await browser().post(action, { state: fields.state, error: "user_cancelled_authorize" }, headers);
    assert.match((await mine.open(no.location)).text, /canceled or refused/);
    assert.equal((await browser().post(action.replace("/apple/", "/google/"), fields, headers)).location, `${app}/auth/social?error=unknown_provider`);
    assert.equal(identities("a-thief"), 0);
  });
  const { totpAt } = await import(join(dir, "nodes/v1/auth/lib/lib.mjs"));
  const totpNow = (ahead = 0) => totpAt("JBSWY3DPEHPK3PXP", Math.floor(Date.now() / 30000) + ahead);
  const key = { "idempotency-key": "0123456789abcdef0123456789abcdef" };
  const again = {};
  await test("two-factor: the session waits for the code", async () => {
    assert.equal((await browser().post(`${app}/auth/social/totp`, { totpCode: "123456" })).status, 401);
    sql(`INSERT INTO blok_auth_totp (user_id, secret, confirmed_at, created_at) SELECT id, 'JBSWY3DPEHPK3PXP', 1, 1 FROM blok_auth_users WHERE email = 'ana@gmail.com' RETURNING user_id`);
    const b = browser();
    const page = await b.open(start("google"));
    assert.equal(page.url, `${app}/auth/social/totp`);
    assert.equal(b.cookie(app, "blok_session"), undefined);
    assert.equal((await b.post(`${app}/auth/social/totp`, { totpCode: "000000" })).status, 401);
    const ended = await b.post(`${app}/auth/social/totp`, { totpCode: totpNow() });
    assert.equal(ended.location, `${app}/auth/me`, ended.text);
    assert.deepEqual(me(await b.visit(ended.location)), ana);
  });
  await test("two-factor: a new account joins only after it", async () => {
    sql("DELETE FROM blok_limits RETURNING 1"); // Three codes per e-mail in ten minutes: Ana had hers.
    fake.who.github = github(51, "ana@gmail.com");
    const b = browser();
    const { code } = await held(b, "github");
    again.code = code;
    const next = await confirm(b, code, key);
    assert.equal(next.location, `${app}/auth/social/totp`, next.text);
    const early = identities("51");
    const totpCode = again.totpCode = totpNow(1);
    const ended = await b.post(`${app}/auth/social/totp`, { totpCode }, key);
    assert.equal(ended.location, `${app}/auth/me`, ended.text);
    assert.deepEqual([early, identities("51")], [0, 1]);
    assert.deepEqual(me(await b.visit(ended.location)), ana);
  });
  await test("a form sent again belongs to its own browser", async () => {
    const { code, totpCode } = again;
    for (const [path, fields] of [["totp", { totpCode }], ["confirm", { code }]]) {
      const other = browser();
      await other.post(`${app}/auth/social/${path}`, fields, key);
      for (const name of ["blok_session", "blok_social_mfa", "blok_mfa_pending"]) assert.equal(other.cookie(app, name), undefined, `${path}: ${name}`);
    }
  });
  await test("on https the cookies of a sign-in are this host's own", async () => {
    const at = await freePort();
    await serve(at, { BLOK_PUBLIC_URL: PUBLIC });
    const here = (url) => url.replace(PUBLIC, `http://127.0.0.1:${at}`);
    const from = `http://127.0.0.1:${at}`;
    fake.who.github = github(61, "host@example.com");
    const b = browser();
    const out = await b.visit(`${from}/auth/social/github/start`);
    const state = new URL(out.location).searchParams.get("state");
    assert.equal(b.cookie(from, "__Host-blok_social_state"), state);
    assert.equal(b.cookie(from, "blok_social_state"), undefined);
    const back = here((await b.visit(out.location)).location);
    const plain = await browser().visit(back, { headers: { cookie: `blok_social_state=${state}` } });
    assert.equal(new URL(plain.location).search, "?error=invalid_state");
    const page = await b.visit(back);
    assert.equal(new URL(page.location).pathname, "/auth/social/confirm");
    const token = b.cookie(from, "__Host-blok_social_pending");
    assert.ok(token);
    const { code } = mails().at(-1);
    const no = await browser().post(`${from}/auth/social/confirm`, { code }, { cookie: `blok_social_pending=${token}` });
    assert.equal(no.location && new URL(no.location).search, "?error=invalid_state", no.text);
    const joined = await b.post(`${from}/auth/social/confirm`, { code });
    assert.ok(b.cookie(from, "blok_session"), joined.text);
  });
  await test("an app that sends no e-mail says so, and promises no code", async () => {
    const sends = readFileSync(deliver, "utf8");
    writeFileSync(deliver, JSON.stringify({ ...wf, steps: wf.steps.filter((s) => s.name !== "send") }, null, 2));
    try {
      let page;
      for (const until = Date.now() + 20_000; Date.now() < until; await new Promise((r) => setTimeout(r, 250))) {
        fake.who.github = github(71, `nomail${Date.now()}@example.com`);
        page = await browser().open(start("github"));
        if (page.url !== `${app}/auth/social/confirm`) break;
      }
      assert.equal(page.url, `${app}/auth/social?error=mail_not_set_up`, page.text);
      assert.match(page.text, /this app cannot send e-mail yet/);
      // An account that shares no address is not asked for one either.
      fake.who.github = github(72, null);
      assert.equal((await browser().open(start("github"))).url, `${app}/auth/social?error=mail_not_set_up`);
      // Who needs no code still enters.
      fake.who.google = { sub: "g-ana", email: "ana@gmail.com", email_verified: true };
      assert.equal((await browser().open(start("google"))).status, 200);
      assert.equal(identities("71"), 0);
    } finally {
      writeFileSync(deliver, sends);
    }
  });
  await test("no secret in the log, in a page or in what the runs keep", async () => {
    await new Promise((r) => setTimeout(r, 1500));
    const kept = stored();
    assert.ok(given.size > 10);
    const codes = mails().map((m) => `"${m.code}"`);
    for (const secret of [SECRET, apple.privateKey.split("\n")[1], "ghu_", "ya29.", ...given, ...codes]) {
      assert.ok(!log.includes(secret), `${secret.slice(0, 6)}.. is in the log`);
      const where = kept.indexOf(secret);
      assert.ok(where < 0, `${secret.slice(0, 6)}.. is in the database: ${kept.slice(Math.max(0, where - 160), Math.max(0, where)).replace(/[^ -~]/g, ".")}`);
    }
    assert.ok(!(await browser().visit(`${app}/auth/social`)).text.includes("client-1"));
  });
  if (failed.length) throw new Error(`${failed.length} failed:\n${failed.join("\n\n")}`);
  console.log(JSON.stringify({ passed: done }));
} catch (err) {
  console.error(`after: ${done.join("; ")}\n${err.stack}\n--- log\n${log.slice(-4000)}`);
  process.exitCode = 1;
} finally {
  for (const dev of servers) dev.kill("SIGTERM");
  fake.close();
}
