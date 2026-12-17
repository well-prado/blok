// The deploy job's `db` steps: start writes once what the long steps read; the record steps store
// what the long steps answered, in order (ADR 0027 §4 keeps a db step's transaction open until it
// ends, so the steps that call Azure, GitHub or Postgres write nothing).
import { describe, expect, test } from "bun:test";
import { loadKey, unseal } from "../../lib/seal.ts";
import start from "../../nodes/v1/build/start/start.ts";
import image from "../../nodes/v1/build/image/image.ts";
import record from "../../nodes/v1/publish/record/record.ts";
import clockRecord from "../../nodes/v1/clock/record/record.ts";
import { ctxFor, deploy, PG, project, ROOT_KEY, testDb } from "./harness.ts";

const phases = (t: ReturnType<typeof testDb>, id: string) =>
  JSON.parse(t.rows("SELECT phases_json FROM cloud_deploys WHERE id = ?1", id)[0].phases_json).map((p: any) => `${p.name}:${p.status}`);

describe("build/start", () => {
  test("marks the deploy building, makes the JWT secret and the database row once", async () => {
    const t = testDb();
    project(t, "p1", { tier: "always_on" });
    deploy(t, "d1", "p1", 1, { settings: { branch: "main", root_dir: "", plan: "always_on", region: "centralus", env: [], connections: [] } });
    deploy(t, "d2", "p1", 2, { settings: { branch: "main", root_dir: "", plan: "always_on", region: "centralus", env: [], connections: [] } });
    // d1 is superseded by d2: only d2 runs.
    await start({ deploy_id: "d1" }, ctxFor(t, PG));
    const out = await start({ deploy_id: "d2" }, ctxFor(t, PG, { stepKey: "run_9:start" }));
    expect(out).toEqual({ skip: false, mode: "build", reason: "" });
    expect(t.rows("SELECT status, run_id FROM cloud_deploys WHERE id = 'd2'")[0]).toEqual({ status: "building", run_id: "run_9" });
    expect(phases(t, "d2")).toEqual(["build:running", "start:pending", "live:pending"]);
    const db = t.rows("SELECT server, db_name, role, password_sealed FROM cloud_databases WHERE project_id = 'p1'")[0];
    expect(db).toMatchObject({ server: "private.example", db_name: "app_p1", role: "app_p1" });
    const key = await loadKey({ key: ROOT_KEY });
    expect(await unseal(key, db.password_sealed)).toMatch(/^[0-9a-f]{32}$/);
    const jwt = t.rows("SELECT jwt_sealed FROM cloud_projects WHERE id = 'p1'")[0].jwt_sealed;
    expect(await unseal(key, jwt)).toMatch(/^[0-9a-f]{64}$/);

    // A later deploy keeps both.
    deploy(t, "d3", "p1", 3, { settings: { branch: "main", root_dir: "", plan: "always_on", region: "centralus", env: [], connections: [] } });
    t.db.query("UPDATE cloud_deploys SET status = 'failed' WHERE id = 'd2'").run();
    await start({ deploy_id: "d3" }, ctxFor(t, PG));
    expect(t.rows("SELECT password_sealed FROM cloud_databases")[0].password_sealed).toBe(db.password_sealed);
    expect(t.rows("SELECT jwt_sealed FROM cloud_projects")[0].jwt_sealed).toBe(jwt);
  });

  test("a project whose database lives on the other server refuses a plan change", async () => {
    const t = testDb();
    project(t, "p1");
    deploy(t, "d1", "p1", 1);
    await start({ deploy_id: "d1" }, ctxFor(t, PG));
    t.db.query("UPDATE cloud_deploys SET status = 'failed' WHERE id = 'd1'").run();
    deploy(t, "d2", "p1", 2, { settings: { branch: "main", root_dir: "", plan: "always_on", region: "centralus", env: [], connections: [] } });
    const e = await start({ deploy_id: "d2" }, ctxFor(t, PG)).catch((x) => x);
    expect(e.code).toBe("plan_change_unsupported");
  });

  test("a rollback takes the target's image and skips the build", async () => {
    const t = testDb();
    project(t, "p1");
    deploy(t, "d1", "p1", 1, { status: "superseded", image: "cr/apps/p1:d1", detection: { crons: [] } });
    deploy(t, "d2", "p1", 2, { kind: "rollback", rollback_of: "d1" });
    expect((await start({ deploy_id: "d2" }, ctxFor(t, PG))).mode).toBe("rollback");
    expect(t.rows("SELECT image, detection_json FROM cloud_deploys WHERE id = 'd2'")[0]).toEqual({ image: "cr/apps/p1:d1", detection_json: '{"crons":[]}' });
    expect(phases(t, "d2")).toEqual(["build:skipped", "start:running", "live:pending"]);
  });

  test("a rollback to a deploy without an image fails", async () => {
    const t = testDb();
    project(t, "p1");
    deploy(t, "d1", "p1", 1, { status: "failed" });
    deploy(t, "d2", "p1", 2, { kind: "rollback", rollback_of: "d1" });
    expect((await start({ deploy_id: "d2" }, ctxFor(t, PG)).catch((x) => x)).code).toBe("rollback_target_missing");
  });
});

describe("the record steps", () => {
  test("store the build, the release and the arrival in order", async () => {
    const t = testDb();
    project(t, "p1", { tier: "always_on" });
    deploy(t, "d0", "p1", 1, { status: "live" });
    t.db.query("UPDATE cloud_projects SET current_deploy_id = 'd0' WHERE id = 'p1'").run();
    deploy(t, "d1", "p1", 2, { status: "building" });
    const ctx = ctxFor(t);

    await image({ deploy_id: "d1", stage: "started", sha: "abc", message: "fix", acr_run_id: "r1", log_link: "https://log", detection: { crons: [] } }, ctx);
    expect(t.rows("SELECT sha, message, acr_run_id, log_link, detection_json FROM cloud_deploys WHERE id = 'd1'")[0]).toEqual({
      sha: "abc",
      message: "fix",
      acr_run_id: "r1",
      log_link: "https://log",
      detection_json: '{"crons":[]}',
    });
    expect(await image({ deploy_id: "d1", stage: "built", skip: true }, ctx)).toEqual({ recorded: false });
    await image({ deploy_id: "d1", stage: "built", image: "cr/apps/p1:d2@sha256:1", digest: "sha256:1" }, ctx);
    expect(phases(t, "d1")).toEqual(["build:done", "start:running", "live:pending"]);

    // live before released does nothing: the deploy is not starting yet.
    expect(await record({ deploy_id: "d1", stage: "live", url: "https://x" }, ctx)).toEqual({ recorded: false });
    await record({ deploy_id: "d1", stage: "released", revision: "ca-p1--d2" }, ctx);
    expect(t.rows("SELECT status, revision FROM cloud_deploys WHERE id = 'd1'")[0]).toEqual({ status: "starting", revision: "ca-p1--d2" });
    await record({ deploy_id: "d1", stage: "live", revision: "ca-p1--d2", url: "https://ca-p1.example" }, ctx);
    expect(t.rows("SELECT id, status FROM cloud_deploys ORDER BY n")).toEqual([
      { id: "d0", status: "superseded" },
      { id: "d1", status: "live" },
    ]);
    expect(t.rows("SELECT status, url, current_deploy_id FROM cloud_projects")[0]).toEqual({ status: "running", url: "https://ca-p1.example", current_deploy_id: "d1" });
    expect(phases(t, "d1")).toEqual(["build:done", "start:done", "live:done"]);
  });
});

describe("clock/record", () => {
  test("stores planned and made wakes, keeps a woke_at, forgets planned ones that passed", async () => {
    const t = testDb();
    project(t, "p1");
    const ctx = ctxFor(t);
    const w = (at: string, woke_at: string | null) => ({ project_id: "p1", at, kind: "cron", target: "workflows/x@1", reason: "cron", woke_at });
    await clockRecord({ now: "2026-12-17T12:00:30.000Z", projects: ["p1"], wakes: [w("2026-12-17T12:01:00.000Z", "2026-12-17T12:00:40.000Z"), w("2026-12-17T12:02:00.000Z", null)] }, ctx);
    // The next minute: 12:02 is due now but its wake failed (null); it keeps the earlier woke_at of 12:01.
    await clockRecord({ now: "2026-12-17T12:01:30.000Z", projects: ["p1"], wakes: [w("2026-12-17T12:01:00.000Z", null), w("2026-12-17T12:02:00.000Z", null)] }, ctx);
    expect(t.rows("SELECT at, woke_at FROM cloud_wakes ORDER BY at")).toEqual([
      { at: "2026-12-17T12:01:00.000Z", woke_at: "2026-12-17T12:00:40.000Z" },
      { at: "2026-12-17T12:02:00.000Z", woke_at: null },
    ]);
    await clockRecord({ now: "2026-12-17T12:05:00.000Z", projects: ["p1"], wakes: [] }, ctx);
    expect(t.rows("SELECT at FROM cloud_wakes")).toEqual([{ at: "2026-12-17T12:01:00.000Z" }]);
    // A project deleted between the tick and the record: its wakes are dropped, not an error.
    await clockRecord({ now: "2026-12-17T12:05:00.000Z", wakes: [{ ...w("2026-12-17T12:06:00.000Z", null), project_id: "gone" }] }, ctx);
    expect(t.rows("SELECT COUNT(*) AS n FROM cloud_wakes")[0].n).toBe(1);
  });
});
