import { describe, expect, test } from "bun:test";
import {
  failPhases,
  logLevel,
  releaseValues,
  type Settings,
  secretPart,
  setPhase,
  shouldDeploy,
  WAKE_AHEAD_MS,
  wakes,
} from "../../lib/wiring/deploy.ts";

const settings = (extra: Partial<Settings> = {}): Settings => ({
  branch: "main",
  root_dir: "",
  plan: "always_on",
  region: "centralus",
  env: [
    { key: "LOG_LEVEL", kind: "plain", version: 2 },
    { key: "API_KEY", kind: "secret", version: 1 },
    { key: "BLOK_JWT_SECRET", kind: "secret", version: 3 },
  ],
  connections: [{ name: "asaas", fields: ["api_key"], version: 4 }],
  ...extra,
});

// "Sealing" here is a visible prefix, so a test sees which version was opened.
const open = async (s: string) => s.replace(/^sealed:/, "");

describe("releaseValues", () => {
  test("opens each key and connection at the version the deploy recorded, never the latest", async () => {
    const env = new Map([
      ["LOG_LEVEL:1", "sealed:debug"],
      ["LOG_LEVEL:2", "sealed:info"],
      ["LOG_LEVEL:3", "sealed:warn"],
      ["API_KEY:1", "sealed:k1"],
      ["BLOK_JWT_SECRET:3", "sealed:jwt"],
    ]);
    const connections = new Map([["asaas:4", 'sealed:{"api_key":"a4"}'], ["asaas:5", 'sealed:{"api_key":"a5"}']]);
    const r = await releaseValues(settings(), { env, connections }, open);
    expect(r.variables).toEqual([
      { name: "LOG_LEVEL", value: "info", secret: false },
      { name: "API_KEY", value: "k1", secret: true },
    ]);
    expect(r.jwtSecret).toBe("jwt");
    expect(r.connections).toEqual({ asaas: { api_key: "a4" } });
  });

  test("a recorded version that is gone fails settings_missing instead of deploying something else", async () => {
    const env = new Map([["LOG_LEVEL:3", "sealed:warn"]]);
    const e = await releaseValues(settings(), { env, connections: new Map() }, open).catch((x) => x);
    expect(e.code).toBe("settings_missing");
    expect(e.message).toContain("LOG_LEVEL version 2");
  });

  test("no BLOK_JWT_SECRET of the user's own: jwtSecret is null (the project's is used)", async () => {
    const r = await releaseValues(settings({ env: [], connections: [] }), { env: new Map(), connections: new Map() }, open);
    expect(r).toEqual({ variables: [], connections: {}, jwtSecret: null });
  });
});

describe("secretPart", () => {
  test("ignores plain variables, follows secrets, the JWT secret and connections", () => {
    const base = secretPart(settings());
    const plain = settings();
    plain.env[0]!.version = 9;
    expect(secretPart(plain)).toBe(base);
    const secret = settings();
    secret.env[1]!.version = 2;
    expect(secretPart(secret)).not.toBe(base);
    expect(secretPart(settings({ connections: [{ name: "asaas", fields: ["api_key"], version: 5 }] }))).not.toBe(base);
  });
});

describe("phases", () => {
  const fresh = () => ["build", "start", "live"].map((name) => ({ name, status: "pending", started_at: null, finished_at: null }));

  test("running stamps the start, done stamps the end and keeps the start", () => {
    const p = setPhase(setPhase(fresh(), "build", "running", "t1"), "build", "done", "t2");
    expect(p[0]).toEqual({ name: "build", status: "done", started_at: "t1", finished_at: "t2" });
  });

  test("failure lands on the running phase, else the first pending one", () => {
    expect(failPhases(setPhase(fresh(), "build", "running", "t1"), "t2").map((p) => p.status)).toEqual(["failed", "pending", "pending"]);
    const built = setPhase(fresh(), "build", "done", "t1");
    expect(failPhases(built, "t2").map((p) => p.status)).toEqual(["done", "failed", "pending"]);
  });
});

describe("shouldDeploy (the webhook nudge)", () => {
  test("deploys a head that is neither live nor on its way", () => {
    expect(shouldDeploy("bbb", [{ id: "d1", sha: "aaa", status: "live" }], "d1")).toBe(true);
    expect(shouldDeploy("bbb", [], null)).toBe(true);
  });

  test("skips the head the live deploy runs", () => {
    expect(shouldDeploy("aaa", [{ id: "d1", sha: "aaa", status: "live" }], "d1")).toBe(false);
  });

  test("skips the head a deploy in flight builds, and a queued deploy that has no sha yet", () => {
    for (const status of ["queued", "building", "starting"]) {
      expect(shouldDeploy("bbb", [{ id: "d2", sha: "bbb", status }], "d1")).toBe(false);
    }
    expect(shouldDeploy("bbb", [{ id: "d2", sha: null, status: "queued" }], "d1")).toBe(false);
  });

  test("a failed deploy of the head does not block a new one", () => {
    expect(shouldDeploy("bbb", [{ id: "d2", sha: "bbb", status: "failed" }], "d1")).toBe(true);
  });
});

describe("wakes (the clock)", () => {
  const now = Date.parse("2026-12-17T12:00:30Z");

  test("nothing pending: nothing due", () => {
    expect(wakes(now, { runs: [], queued: 0 }, [])).toEqual({ due: [], upcoming: [] });
  });

  test("queued jobs wake now", () => {
    const { due } = wakes(now, { runs: [], queued: 2 }, []);
    expect(due).toEqual([{ at: Date.parse("2026-12-17T12:00:00Z"), kind: "run", target: "queue", reason: "2 queued job(s)" }]);
  });

  test("a run due within 75 s wakes now, a later one is planned, one past a day is left out", () => {
    const runs = [
      { run_id: "r1", next_at_ms: now + WAKE_AHEAD_MS },
      { run_id: "r2", next_at_ms: now + WAKE_AHEAD_MS + 1 },
      { run_id: "r3", next_at_ms: now + 2 * 86_400_000 },
    ];
    const { due, upcoming } = wakes(now, { runs, queued: 0 }, []);
    expect(due.map((w) => w.target)).toEqual(["r1"]);
    expect(upcoming.map((w) => w.target)).toEqual(["r2"]);
  });

  test("a cron firing in the next minute wakes now and its next fire is planned; a bad one is skipped", () => {
    const crons = [
      { id: "workflows/sweep@1", schedule: "* * * * *" },
      { id: "workflows/nightly@1", schedule: "0 3 * * *", timezone: "America/Sao_Paulo" },
      { id: "workflows/bad@1", schedule: "61 * * * *" },
      { id: "workflows/tz@1", schedule: "* * * * *", timezone: "Mars/Olympus" },
    ];
    const { due, upcoming } = wakes(now, { runs: [], queued: 0 }, crons);
    expect(due).toEqual([{ at: Date.parse("2026-12-17T12:01:00Z"), kind: "cron", target: "workflows/sweep@1", reason: "cron * * * * * (UTC)" }]);
    expect(upcoming.map((w) => [w.target, new Date(w.at).toISOString()])).toEqual([
      ["workflows/sweep@1", "2026-12-17T12:02:00.000Z"],
      ["workflows/nightly@1", "2026-12-18T06:00:00.000Z"],
    ]);
  });
});

describe("logLevel", () => {
  test("reads a JSON level or the first level word", () => {
    expect(logLevel('{"level":"ERROR","msg":"x"}')).toBe("error");
    expect(logLevel('{"level":"warn"}')).toBe("warn");
    expect(logLevel("2026-12-17T12:00:00Z  WARN blok_server: slow")).toBe("warn");
    expect(logLevel("thread panicked: PANIC")).toBe("error");
    expect(logLevel("DEBUG pool ready")).toBe("debug");
    expect(logLevel("listening on :8080")).toBe("info");
    expect(logLevel("{not json")).toBe("info");
  });
});
