// Signs people in with Google and GitHub in a real app under `blokctl dev`, against stand-ins of
// both: `node driver.mjs <blokctl> <app folder>`. The app has @blok/auth --with social,totp and the
// mails it sends in .mail (one JSON a line).
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createServer } from "node:net";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { browser, fakeProviders } from "./providers.mjs";

const [, , blokctl, dir] = process.argv;
const SECRET = "client-secret-never-shown";
const port = await new Promise((done) => {
  const s = createServer().listen(0, "127.0.0.1", () => { const { port } = s.address(); s.close(() => done(port)); });
});
const app = `http://127.0.0.1:${port}`;
const fake = await fakeProviders({ clientId: "client-1", clientSecret: SECRET, redirectUris: () => ["google", "github"].map((p) => `${app}/auth/social/${p}/callback`) });

mkdirSync(join(dir, "workflows/v1/probe/me"), { recursive: true });
mkdirSync(join(dir, "nodes/v1/probe/mail"), { recursive: true });
writeFileSync(join(dir, "nodes/v1/probe/mail/mail.contract.json"), JSON.stringify({ id: "probe/mail@1", description: "Keeps the mails the test reads.", input: { type: "object" }, output: { type: "object", additionalProperties: false, properties: {} }, errors: [], effects: ["http"], reuse: { checked: ["mail/send@1"], why: "A test reads it." } }));
writeFileSync(join(dir, "nodes/v1/probe/mail/mail.mjs"), `import { appendFileSync } from "node:fs";\nexport default async (input) => { appendFileSync(${JSON.stringify(join(dir, ".mail"))}, JSON.stringify(input) + "\\n"); return {}; };\n`);
const deliver = join(dir, "workflows/v1/auth/deliver-code/deliver-code.json");
const wf = JSON.parse(readFileSync(deliver, "utf8"));
if (!wf.steps.some((s) => s.name === "send")) wf.steps.push({ name: "send", node: "probe/mail@1", inputs: { to: "${request.body.email}", code: "${request.body.secret}" } });
writeFileSync(deliver, JSON.stringify(wf, null, 2));
const fields = { "google.clientId": "client-1", "google.clientSecret": SECRET, "google.baseUrl": `${fake.base}/google`, "github.clientId": "client-1", "github.clientSecret": SECRET, "github.baseUrl": `${fake.base}/github` };
writeFileSync(join(dir, ".blok/connections.secret.json"), JSON.stringify({ connections: { social: { provider: "social", fields } } }));

const env = { ...process.env };
delete env.BLOK_PUBLIC_URL;
let log = "";
const dev = spawn(blokctl, ["dev", "--port", String(port)], { cwd: dir, env });
for (const out of [dev.stdout, dev.stderr]) out.on("data", (d) => (log += d));
const mails = () => (existsSync(join(dir, ".mail")) ? readFileSync(join(dir, ".mail"), "utf8").trim().split("\n").filter(Boolean).map((l) => JSON.parse(l)) : []);
const start = (p, back = "/auth/me") => `${app}/auth/social/${p}/start?returnTo=${encodeURIComponent(back)}`;
const me = (page) => JSON.parse(page.text);
const github = (id, email, verified = true) => ({ id, login: `u${id}`, emails: email ? [{ email, primary: true, verified }] : null });
const done = [];
const test = async (name, run) => { await run(); done.push(name); };

try {
  for (let i = 0; ; i += 1) {
    if (await fetch(`${app}/health`).then((r) => r.ok, () => false)) break;
    if (i > 150) throw new Error(`the app did not start:\n${log}`);
    await new Promise((r) => setTimeout(r, 200));
  }
  let ana;
  await test("Google: from the button to a page that needs a session", async () => {
    fake.who.google = { sub: "g-ana", email: "ana@gmail.com", email_verified: true };
    const b = browser();
    const page = await b.visit(`${app}/auth/social?returnTo=/auth/me`);
    assert.match(page.text, /Continue with Google[\s\S]*Continue with GitHub/);
    assert.ok(!page.text.includes("Test sign-in"));
    const href = /href="(\/auth\/social\/google[^"]+)"/.exec(page.text)[1];
    const end = await b.open(`${app}${href}`);
    assert.equal(end.status, 200, end.text);
    ana = me(end);
  });
  await test("GitHub: a new person; the second sign-in is the same user", async () => {
    fake.who.github = github(11, "rui@example.com");
    const first = me(await browser().open(start("github")));
    fake.who.github = github(11, "moved@example.com");
    assert.deepEqual(me(await browser().open(start("github"))), first);
  });
  await test("takeover: GitHub with Ana's e-mail gets no session, only a code sent to Ana", async () => {
    fake.who.github = github(666, "ana@gmail.com");
    const b = browser();
    const before = mails().length;
    const page = await b.open(start("github"));
    assert.equal(page.url, `${app}/auth/social/confirm`);
    assert.equal(b.cookie(app, "blok_session"), undefined);
    assert.equal(mails().length, before + 1);
    const { to, code } = mails().at(-1);
    assert.equal(to, "ana@gmail.com");
    assert.ok(!page.text.includes(code));
    const wrong = code === "000000" ? "111111" : "000000";
    const no = await b.post(`${app}/auth/social/confirm`, { code: wrong });
    assert.equal(no.status, 401, JSON.stringify(no).replace(/<style>[\s\S]*<.style>/, ""));
    assert.equal((await b.visit(`${app}/auth/me`)).status, 401);
    // Somebody else's browser cannot end it, code or not.
    assert.equal((await browser().post(`${app}/auth/social/confirm`, { code })).status, 401);
    // Ana, who reads the mail, joins the two; from then on GitHub opens her account.
    const joined = await b.post(`${app}/auth/social/confirm`, { code });
    assert.equal(joined.location, `${app}/auth/me`, joined.text);
    assert.deepEqual(me(await b.visit(joined.location)), ana);
    assert.deepEqual(me(await browser().open(start("github"))), ana);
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
    const joined = await b.post(`${app}/auth/social/confirm`, { code });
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
  await test("two-factor: the session waits for the code", async () => {
    assert.equal((await browser().post(`${app}/auth/social/totp`, { totpCode: "123456" })).status, 401);
    const db = new DatabaseSync(join(dir, ".blok/dev.sqlite"));
    db.exec(`INSERT INTO blok_auth_totp (user_id, secret, confirmed_at, created_at) SELECT id, 'JBSWY3DPEHPK3PXP', 1, 1 FROM blok_auth_users WHERE email = 'ana@gmail.com'`);
    db.close();
    const b = browser();
    const page = await b.open(start("google"));
    assert.equal(page.url, `${app}/auth/social/totp`);
    assert.equal(b.cookie(app, "blok_session"), undefined);
    assert.equal((await b.post(`${app}/auth/social/totp`, { totpCode: "000000" })).status, 401);
    const { totpAt } = await import(join(dir, "nodes/v1/auth/lib/lib.mjs"));
    const ended = await b.post(`${app}/auth/social/totp`, { totpCode: totpAt("JBSWY3DPEHPK3PXP", Math.floor(Date.now() / 30000)) });
    assert.equal(ended.location, `${app}/auth/me`, ended.text);
    assert.deepEqual(me(await b.visit(ended.location)), ana);
  });
  await test("no secret in the log, in a page or in what the runs keep", async () => {
    const kept = readFileSync(join(dir, ".blok/dev.sqlite")).toString("latin1") + (existsSync(join(dir, ".blok/dev.sqlite-wal")) ? readFileSync(join(dir, ".blok/dev.sqlite-wal")).toString("latin1") : "");
    for (const secret of [SECRET, "ghu_", "ya29."]) {
      assert.ok(!log.includes(secret), `${secret} is in the log`);
      assert.ok(!kept.includes(secret), `${secret} is in the database`);
    }
    assert.ok(!(await browser().visit(`${app}/auth/social`)).text.includes("client-1"));
  });
  console.log(JSON.stringify({ passed: done }));
} catch (err) {
  console.error(`after: ${done.join("; ")}\n${err.stack}\n--- log\n${log.slice(-4000)}`);
  process.exitCode = 1;
} finally {
  dev.kill("SIGTERM");
  fake.close();
}
