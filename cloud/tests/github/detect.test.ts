import { afterAll, describe, expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { type Reader, cronEveryMinutes, detectProject, localReader, workflowKey } from "../../lib/detect";

const memory = (files: Record<string, string>, truncated = false): Reader => ({
  tree: () => Object.keys(files),
  read: async (path) => files[path] ?? null,
  truncated,
});

const wf = (trigger: unknown, version?: string) =>
  JSON.stringify({ $schema: "x", name: "W", ...(version ? { version } : {}), trigger, steps: [] });
const contract = (id: string, effects: string[], connections?: unknown) =>
  JSON.stringify({ id, input: {}, output: {}, effects, ...(connections ? { connections } : {}) });

const APP: Record<string, string> = {
  "README.md": "# repo",
  "app/blok.json": JSON.stringify({
    name: "shop",
    runtimes: { enabled: { "runtime.bun": {}, "runtime.python3": {} } },
    env: ["BLOK_PUBLIC_URL"],
  }),
  "app/Dockerfile": "FROM x",
  "app/workflows/v1/orders/create/create.json": wf({ http: { method: "POST", path: "/orders" } }),
  "app/workflows/v1/orders/sweep/sweep.json": wf({ cron: { schedule: "*/10 * * * *" }, queue: { name: "sweep" } }, "2.0.0"),
  "app/workflows/v1/report/report.json": wf({ cron: { schedule: "0 4 * * *", timezone: "America/Sao_Paulo" } }),
  "app/workflows/v1/tool/tool.json": wf({ mcp: { description: "t" } }),
  "app/workflows/v1/broken/broken.json": "{ not json",
  "app/workflows/v1/code/code.ts": 'export default workflow({ trigger: http.post("/c") }, async () => {});',
  "app/workflows/v1/code/types.ts": "export type X = 1;",
  "app/workflows/v1/rust/rust.rs": "#[workflow]\nasync fn rust() {}",
  "app/nodes/v1/orders/create/create.contract.json": contract("orders/create@1", ["db"], {
    psp: { provider: "asaas" },
    mail: { provider: "resend", optional: true },
  }),
  "app/nodes/v1/orders/notify/notify.contract.json": contract("orders/notify@1", ["http"], {
    mail: { provider: "resend", optional: true },
  }),
  "app/nodes/v1/bad/bad.contract.json": "[1,2",
  "app/migrations/0001_orders.sql": "create table orders();",
  "app/migrations/0002_items.sql": "create table items();",
  "app/migrations/notes.sql": "-- stray",
  "app/migrations/README.md": "x",
  "app/tests/fixtures/mini/blok.json": JSON.stringify({ name: "mini" }),
  "node_modules/pkg/blok.json": "{}",
  ".blok/blok.json": "{}",
};

describe("detectProject", () => {
  test("reads a project under a root directory", async () => {
    const d = await detectProject(memory(APP));
    expect(d.root_dir).toBe("app");
    expect(d.blok_json_paths).toEqual(["app/blok.json", "app/tests/fixtures/mini/blok.json"]);
    expect(d.name).toBe("shop");
    expect(d.runtimes).toEqual(["runtime.bun", "runtime.python3"]);
    expect(d.env).toEqual(["BLOK_PUBLIC_URL"]);
    expect(d.workflows).toEqual({ total: 7, http: 1, cron: 2, queue: 1, mcp: 1, code: 2 });
    expect(d.crons).toEqual([
      { id: "workflows/orders/sweep@2", schedule: "*/10 * * * *", timezone: "UTC" },
      { id: "workflows/report@1", schedule: "0 4 * * *", timezone: "America/Sao_Paulo" },
    ]);
    expect(d.migrations).toBe(2);
    expect(d.connections).toEqual([
      { name: "mail", provider: "resend", optional: true, nodes: ["orders/create@1", "orders/notify@1"] },
      { name: "psp", provider: "asaas", optional: false, nodes: ["orders/create@1"] },
    ]);
    expect(d.has_dockerfile).toBe(true);
    expect(d.needs_db).toBe(true);
    expect(d.suggested_tier).toBe("always_on");
    const warnings = d.warnings.join("\n");
    expect(warnings).toContain("app/workflows/v1/broken/broken.json: malformed JSON");
    expect(warnings).toContain("app/nodes/v1/bad/bad.contract.json: malformed JSON");
    expect(warnings).toContain("app/migrations/notes.sql is not named NNNN_name.sql");
    expect(warnings).toContain("2 blok.json files");
    expect(warnings).toContain("2 code workflow(s)");
  });

  test("a named root wins over the shallowest", async () => {
    const d = await detectProject(memory(APP), "./app/tests/fixtures/mini/");
    expect(d.root_dir).toBe("app/tests/fixtures/mini");
    expect(d.name).toBe("mini");
    expect(d.workflows.total).toBe(0);
    expect(d.suggested_tier).toBe("hibernate");
    expect(d.needs_db).toBe(false);
  });

  test("a project at the repository root", async () => {
    const d = await detectProject(
      memory({
        "blok.json": JSON.stringify({ name: "solo", runtimes: { enabled: ["runtime.nodejs"] } }),
        "workflows/v1/tick/tick.json": wf({ cron: { schedule: "*/15 * * * *" } }),
        "nodes/v1/read/read.contract.json": contract("read@1", ["db.read"]),
      }),
    );
    expect(d.root_dir).toBe(".");
    expect(d.runtimes).toEqual(["runtime.nodejs"]);
    expect(d.crons).toEqual([{ id: "workflows/tick@1", schedule: "*/15 * * * *", timezone: "UTC" }]);
    expect(d.suggested_tier).toBe("hibernate");
    expect(d.needs_db).toBe(true);
    expect(d.has_dockerfile).toBe(false);
    expect(d.warnings).toEqual([]);
  });

  test("no blok.json, a named root without one, a malformed blok.json, a truncated tree", async () => {
    expect((await detectProject(memory({ "a.txt": "" }))).warnings[0]).toContain("not a BLOK project");
    const named = await detectProject(memory(APP), "nope");
    expect(named.root_dir).toBe("nope");
    expect(named.warnings).toEqual(["no blok.json in nope"]);
    const broken = await detectProject(memory({ "blok.json": "{" }, true));
    expect(broken.name).toBeNull();
    expect(broken.warnings.join("\n")).toContain("cut the file list short");
    expect(broken.warnings.join("\n")).toContain("blok.json: malformed JSON");
  });

  test("an unreadable cron is a warning, not a crash", async () => {
    const d = await detectProject(
      memory({ "blok.json": "{}", "workflows/x/x.json": wf({ cron: { schedule: "every minute" } }) }),
    );
    expect(d.workflows.cron).toBe(1);
    expect(d.crons).toEqual([]);
    expect(d.warnings.join("\n")).toContain("is not a five-field crontab");
  });
});

describe("cronEveryMinutes", () => {
  test.each([
    ["* * * * *", 1],
    ["*/5 * * * *", 5],
    ["*/10 * * * *", 10],
    ["0,30 * * * *", 30],
    ["0 * * * *", 60],
    ["@hourly", 60],
    ["0 4 * * *", 1440],
    ["@daily", 1440],
    ["5,55 0,23 * * *", 10],
    ["0-10/5 9-17 * * 1-5", 5],
    ["0 */6 * * *", 360],
  ])("%s every %d", (schedule, minutes) => {
    expect(cronEveryMinutes(schedule)).toBe(minutes);
  });

  test.each(["", "* * * *", "60 * * * *", "* 24 * * *", "*/0 * * * *", "5-1 * * * *", "a * * * *"])("%p is null", (s) => {
    expect(cronEveryMinutes(s)).toBeNull();
  });
});

test("workflowKey matches blokctl's id rule", () => {
  expect(workflowKey("v1/orders/create/create.json")).toBe("orders/create");
  expect(workflowKey("v1/report/report.json")).toBe("report");
  expect(workflowKey("v2/a/b.ts")).toBe("a/b");
  expect(workflowKey("x.json")).toBe("x");
});

describe("localReader", () => {
  const dir = mkdtempSync(join(tmpdir(), "blok-detect-"));
  afterAll(() => rmSync(dir, { recursive: true, force: true }));

  test("reads a folder like the API tree, skipping hidden folders and node_modules", async () => {
    for (const [path, text] of Object.entries(APP)) {
      mkdirSync(join(dir, dirname(path)), { recursive: true });
      await Bun.write(join(dir, path), text);
    }
    const reader = localReader(dir);
    expect(reader.tree().sort()).toEqual(Object.keys(APP).filter((p) => !p.startsWith(".") && !p.startsWith("node_modules")).sort());
    expect(await reader.read("missing")).toBeNull();
    const sorted = (d: Awaited<ReturnType<typeof detectProject>>) => ({ ...d, warnings: [...d.warnings].sort() });
    expect(sorted(await detectProject(reader))).toEqual(sorted(await detectProject(memory(APP))));
  });
});
