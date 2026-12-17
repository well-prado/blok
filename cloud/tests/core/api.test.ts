// Block A's API under `blokctl dev`, on a temp copy of cloud/ with a fresh SQLite database.
// BLOKCTL picks the binary (default: `blokctl` on PATH). BLOK_TEST_PG (an admin URL such as
// postgres://postgres@127.0.0.1:5432/postgres) runs it on a fresh Postgres database instead.
import { SQL } from "bun";
import { afterAll, beforeAll, expect, test } from "bun:test";
import { cpSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, relative } from "node:path";

const APP = join(import.meta.dir, "../..");
const BLOKCTL = process.env.BLOKCTL || "blokctl";
const PG = process.env.BLOK_TEST_PG;
const PG_DB = `blok_cloud_test_${crypto.randomUUID().slice(0, 8)}`;
const SECRET = "sk_test_secret_value_1";
const SECRET2 = "sk_test_secret_value_2";
const CONN_SECRET = "conn_test_api_key_1";

let dir = "";
let base = "";
let server: ReturnType<typeof Bun.spawn> | undefined;
let token = "";
let db: SQL;
let admin: SQL | undefined;

beforeAll(async () => {
  let dbUrl: string | undefined;
  if (PG) {
    admin = new SQL(PG);
    await admin.unsafe(`CREATE DATABASE ${PG_DB}`);
    const url = new URL(PG);
    url.pathname = `/${PG_DB}`;
    dbUrl = url.toString();
  }
  dir = mkdtempSync(join(tmpdir(), "blok-cloud-core-"));
  cpSync(APP, dir, {
    recursive: true,
    filter: (src) => {
      const rel = relative(APP, src);
      return rel === "" || (/^(blok\.json|blok\.lock|blocks|migrations|nodes|workflows|lib|\.blok)(\/|$)/.test(rel) && !/\.sqlite|connections\.secret|^\.blok\/(build|vm|packages)/.test(rel));
    },
  });
  const key = Buffer.from(crypto.getRandomValues(new Uint8Array(32))).toString("base64");
  const added = Bun.spawnSync([BLOKCTL, "--cwd", dir, "connection", "add", "root-key", "--name", "root-key", "--field", `key=${key}`]);
  if (added.exitCode !== 0) throw new Error(`connection add failed: ${added.stderr}`);

  const free = Bun.serve({ port: 0, fetch: () => new Response() });
  const port = free.port;
  free.stop(true);
  base = `http://127.0.0.1:${port}`;
  const dev = [BLOKCTL, "--cwd", dir, "dev", "--port", String(port), ...(dbUrl ? ["--db", dbUrl] : [])];
  server = Bun.spawn(dev, { stdout: "ignore", stderr: "pipe" });
  for (let i = 0; i < 300; i++) {
    if (await fetch(`${base}/health`).then((r) => r.ok, () => false)) break;
    if (server.exitCode !== null) throw new Error(`blokctl dev exited: ${await new Response(server.stderr as ReadableStream).text()}`);
    await Bun.sleep(100);
  }
  db = new SQL(dbUrl ?? `sqlite://${join(dir, ".blok/dev.sqlite")}?mode=ro`);
}, 60_000);

afterAll(async () => {
  await db?.close();
  server?.kill();
  await server?.exited;
  if (admin) {
    await admin.unsafe(`DROP DATABASE IF EXISTS ${PG_DB} WITH (FORCE)`);
    await admin.close();
  }
  if (dir) rmSync(dir, { recursive: true, force: true });
});

async function call(method: string, path: string, body?: unknown, auth: string | null = token) {
  const res = await fetch(base + path, {
    method,
    headers: { "content-type": "application/json", ...(auth ? { authorization: `Bearer ${auth}` } : {}) },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const text = await res.text();
  return { status: res.status, text, body: text ? JSON.parse(text) : null };
}

const rows = async (sql: string): Promise<any[]> => [...(await db.unsafe(sql))];
const json = (v: unknown) => JSON.stringify(v, (_, x) => (typeof x === "bigint" ? String(x) : x));
const noSecrets = (text: string) => {
  for (const s of [SECRET, SECRET2, CONN_SECRET]) expect(text).not.toContain(s);
};

let projectId = "";
let firstDeploy = "";

test("signup creates the owner once, then answers 409; login works", async () => {
  expect((await call("GET", "/auth/signup", undefined, null)).body).toEqual({ open: true });
  const short = await call("POST", "/auth/signup", { email: "owner@example.com", password: "short" }, null);
  expect(short.status).toBe(400);

  const first = await call("POST", "/auth/signup", { email: "Owner@Example.com", password: "correct horse" }, null);
  expect(first.status).toBe(201);
  expect(first.body.userId).toBe("usr_owner");
  expect(first.body.token).toBeString();

  const second = await call("POST", "/auth/signup", { email: "intruder@example.com", password: "another pass" }, null);
  expect(second.status).toBe(409);
  expect(second.text).toContain("signup_closed");
  expect((await call("GET", "/auth/signup", undefined, null)).body).toEqual({ open: false });
  expect(await rows("SELECT email FROM blok_auth_users")).toEqual([{ email: "owner@example.com" }]);

  expect((await call("POST", "/auth/login", { email: "owner@example.com", password: "wrong pass!" }, null)).status).toBe(401);
  const login = await call("POST", "/auth/login", { email: "owner@example.com", password: "correct horse" }, null);
  expect(login.status).toBe(200);
  token = login.body.token;
  expect((await call("GET", "/auth/me")).status).toBe(200);
  expect((await call("GET", "/v1/projects", undefined, null)).status).toBe(401);
});

test("create a project: sealed variables, a secret never returned, deploy 1 queued", async () => {
  const bad = await call("POST", "/v1/projects", { name: "x", repo: "a/b", branch: "main", plan: "monthly" });
  expect(bad.status).toBe(400);

  const created = await call("POST", "/v1/projects", {
    name: "Hybrid Pay",
    repo: "well-prado/HybridPay",
    branch: "main",
    root_dir: "gateway/",
    plan: "always_on",
    region: "centralus",
    env: [
      { key: "LOG_LEVEL", value: "debug" },
      { key: "API_SECRET", value: SECRET, kind: "secret" },
    ],
    connections: { asaas: { apiKey: CONN_SECRET } },
  });
  expect(created.status).toBe(201);
  projectId = created.body.project_id;
  firstDeploy = created.body.deploy_id;
  expect(projectId).toMatch(/^prj_/);
  expect(firstDeploy).toMatch(/^dep_/);
  noSecrets(created.text);

  const dup = await call("POST", "/v1/projects", { name: "hybrid-pay", repo: "a/b", branch: "main", plan: "hibernate" });
  expect(dup.status).toBe(409);
  const reserved = await call("POST", "/v1/projects", { name: "BLOKCloud Control", repo: "a/b", branch: "main", plan: "hibernate" });
  expect(reserved.status).toBe(409);
  expect(await rows("SELECT CAST(COUNT(*) AS INTEGER) AS n FROM cloud_deploys")).toEqual([{ n: 1 }]);

  const list = await call("GET", "/v1/projects");
  expect(list.status).toBe(200);
  expect(list.body.projects).toHaveLength(1);
  expect(list.body.projects[0]).toMatchObject({
    id: projectId,
    slug: "hybrid-pay",
    plan: "always_on",
    status: "deploying",
    pending: false,
    last_deploy: { id: firstDeploy, n: 1, kind: "manual", status: "queued" },
  });
  const one = await call("GET", `/v1/projects/${projectId}`);
  expect(one.body).toMatchObject({ id: projectId, name: "Hybrid Pay", root_dir: "gateway/" });

  const settings = await call("GET", `/v1/projects/${projectId}/settings`);
  expect(settings.status).toBe(200);
  expect(settings.body.env).toEqual([
    { key: "API_SECRET", kind: "secret", set: true },
    { key: "LOG_LEVEL", kind: "variable", value: "debug" },
  ]);
  expect(settings.body.connections).toEqual([{ name: "asaas", fields: ["apiKey"], set: true }]);
  expect(settings.body.pending).toBeNull();
  noSecrets(settings.text);

  for (const r of await rows("SELECT value_sealed AS v FROM cloud_env UNION ALL SELECT fields_sealed FROM cloud_connections")) {
    expect(r.v).toMatch(/^v1:/);
  }
  noSecrets(json(await rows("SELECT * FROM cloud_env")));
  noSecrets(json(await rows("SELECT * FROM cloud_connections")));
  noSecrets(json(await rows("SELECT * FROM cloud_projects")));
  noSecrets(json(await rows("SELECT * FROM cloud_deploys")));
  noSecrets(json(await rows("SELECT * FROM cloud_audit")));

  const jobs = await rows("SELECT queue, payload_json, status FROM blok_dispatch");
  expect(jobs).toEqual([{ queue: "deploys", payload_json: JSON.stringify({ deploy_id: firstDeploy }), status: "pending" }]);
});

test("stage, discard and apply pending settings", async () => {
  const staged = await call("PATCH", `/v1/projects/${projectId}/pending`, {
    branch: "dev",
    env: [
      { key: "LOG_LEVEL", value: "info" },
      { key: "NEW_SECRET", value: SECRET2, kind: "secret" },
    ],
  });
  expect(staged.status).toBe(200);
  expect(staged.body.pending).toEqual({
    branch: "dev",
    env: [
      { key: "LOG_LEVEL", kind: "variable", value: "info" },
      { key: "NEW_SECRET", kind: "secret", set: true },
    ],
    connections: [],
  });
  expect(staged.body.env).toContainEqual({ key: "LOG_LEVEL", kind: "variable", value: "debug" });
  noSecrets(staged.text);
  noSecrets(json(await rows("SELECT pending_json FROM cloud_projects")));
  expect((await call("GET", "/v1/projects")).body.projects[0].pending).toBe(true);

  const discarded = await call("DELETE", `/v1/projects/${projectId}/pending`);
  expect(discarded.status).toBe(200);
  expect(discarded.body.pending).toBeNull();
  expect(discarded.body.branch).toBe("main");

  const again = await call("PATCH", `/v1/projects/${projectId}/pending`, {
    env: [{ key: "LOG_LEVEL", value: "warn" }, { key: "API_SECRET", remove: true }],
    connections: { asaas: { apiKey: CONN_SECRET, baseUrl: "https://sandbox.example" } },
  });
  expect(again.body.pending.env).toEqual([
    { key: "LOG_LEVEL", kind: "variable", value: "warn" },
    { key: "API_SECRET", remove: true },
  ]);
  expect((await call("PATCH", `/v1/projects/${projectId}/pending`, { env: [{ key: "1BAD" , value: "x" }] })).status).toBe(400);

  const applied = await call("POST", `/v1/projects/${projectId}/deploys`, { apply_pending: true });
  expect(applied.status).toBe(202);
  expect(applied.body.n).toBe(2);

  const settings = await call("GET", `/v1/projects/${projectId}/settings`);
  expect(settings.body.env).toEqual([{ key: "LOG_LEVEL", kind: "variable", value: "warn" }]);
  expect(settings.body.connections).toEqual([{ name: "asaas", fields: ["apiKey", "baseUrl"], set: true }]);
  expect(settings.body.pending).toBeNull();
  noSecrets(settings.text);

  const redeploy = await call("POST", `/v1/projects/${projectId}/deploys`, {});
  expect(redeploy.status).toBe(202);
  expect(redeploy.body.n).toBe(3);
});

test("deploy rows keep each deploy's versions; the read API answers them", async () => {
  const list = await call("GET", `/v1/projects/${projectId}/deploys`);
  expect(list.status).toBe(200);
  expect(list.body.deploys.map((d: any) => [d.n, d.kind, d.status])).toEqual([
    [3, "manual", "queued"],
    [2, "manual", "queued"],
    [1, "manual", "queued"],
  ]);
  const [d3, d2, d1] = list.body.deploys;
  expect(d1.settings.env).toEqual([
    { key: "API_SECRET", kind: "secret", version: 1 },
    { key: "LOG_LEVEL", kind: "variable", version: 1 },
  ]);
  expect(d2.settings.env).toEqual([{ key: "LOG_LEVEL", kind: "variable", version: 2 }]);
  expect(d2.settings.connections).toEqual([{ name: "asaas", fields: ["apiKey", "baseUrl"], version: 2 }]);
  expect(d3.settings).toEqual(d2.settings);
  noSecrets(list.text);

  const one = await call("GET", `/v1/deploys/${firstDeploy}`);
  expect(one.status).toBe(200);
  expect(one.body).toMatchObject({ id: firstDeploy, project_id: projectId, n: 1, branch: "main", status: "queued", url: null });
  expect(one.body.phases.map((p: any) => p.name)).toEqual(["build", "start", "live"]);
  expect((await call("GET", "/v1/deploys/dep_nope")).status).toBe(404);
  expect((await call("GET", "/v1/projects/prj_nope")).status).toBe(404);
  expect((await call("GET", "/v1/projects/prj_nope/deploys")).status).toBe(404);
  expect(await rows("SELECT CAST(COUNT(*) AS INTEGER) AS n FROM blok_dispatch WHERE queue = 'deploys'")).toEqual([{ n: 3 }]);

  expect((await call("GET", "/v1/regions")).body.regions[0].id).toBe("centralus");
  expect((await call("GET", "/v1/usage/summary")).body).toEqual({
    projects: 1, deploying: 1, running: 0, asleep: 0, failed: 0, deploys: 3, cost: null,
  });
});

test("every mutation is audited with its actor", async () => {
  // Sorted: rows written in the same millisecond have no order on Postgres.
  const audit = await rows("SELECT actor, action FROM cloud_audit");
  expect(audit.map((a) => a.action).sort()).toEqual([
    "auth.signup",
    "deploy.create",
    "deploy.create",
    "deploy.create",
    "project.create",
    "settings.discard",
    "settings.stage",
    "settings.stage",
    "settings.stage",
  ]);
  expect(new Set(audit.map((a) => a.actor))).toEqual(new Set(["usr_owner"]));
});

test("delete needs the project's exact name", async () => {
  const wrong = await call("DELETE", `/v1/projects/${projectId}`, { confirm_name: "hybrid pay" });
  expect(wrong.status).toBe(400);
  expect(wrong.text).toContain("confirm_mismatch");
  expect((await call("GET", `/v1/projects/${projectId}`)).status).toBe(200);

  const right = await call("DELETE", `/v1/projects/${projectId}`, { confirm_name: "Hybrid Pay" });
  expect(right.status).toBe(200);
  expect(right.body).toEqual({ project_id: projectId, deleted: true });
  expect((await call("GET", `/v1/projects/${projectId}`)).status).toBe(404);
  for (const t of ["cloud_projects", "cloud_deploys", "cloud_env", "cloud_connections"]) {
    expect(await rows(`SELECT CAST(COUNT(*) AS INTEGER) AS n FROM ${t}`)).toEqual([{ n: 0 }]);
  }
  expect(await rows("SELECT actor, object FROM cloud_audit WHERE action = 'project.delete'")).toEqual([
    { actor: "usr_owner", object: projectId },
  ]);
});
