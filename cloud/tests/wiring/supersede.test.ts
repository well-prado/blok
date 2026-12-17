// One deploy of a project at a time (the queue `deploys` runs with concurrency 1), and the newest
// wins: a queued deploy that a newer one of the same project replaces is marked superseded and
// skipped, and so is one still building; one already released goes on to live.
import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import start from "../../nodes/v1/build/start/start.ts";
import { activeDeploy } from "../../lib/wiring/context.ts";
import { ctxFor, deploy, project, testDb } from "./harness.ts";

const status = (t: ReturnType<typeof testDb>, id: string) => t.rows("SELECT status FROM cloud_deploys WHERE id = ?1", id)[0]?.status;

describe("the deploy job", () => {
  test("runs one job at a time", () => {
    const wf = JSON.parse(readFileSync(join(import.meta.dir, "../../workflows/v1/deploys/run/run.json"), "utf8"));
    expect(wf.trigger.queue).toEqual({ name: "deploys", concurrency: 1 });
  });

  test("start takes the newest queued deploy and marks it building", async () => {
    const t = testDb();
    project(t, "p1");
    deploy(t, "d1", "p1", 1);
    const out = await start({ deploy_id: "d1" }, ctxFor(t, {}, { stepKey: "run_1:start" }));
    expect(out).toEqual({ skip: false, mode: "build", reason: "" });
    expect(t.rows("SELECT status, run_id FROM cloud_deploys WHERE id = 'd1'")[0]).toEqual({ status: "building", run_id: "run_1" });
    expect(JSON.parse(t.rows("SELECT phases_json FROM cloud_deploys WHERE id = 'd1'")[0].phases_json)[0].status).toBe("running");
  });

  test("start skips a queued deploy a newer one replaces, and marks it superseded", async () => {
    const t = testDb();
    project(t, "p1");
    deploy(t, "d1", "p1", 1);
    deploy(t, "d2", "p1", 2);
    expect((await start({ deploy_id: "d1" }, ctxFor(t))).skip).toBe(true);
    expect(status(t, "d1")).toBe("superseded");
    expect(await start({ deploy_id: "d2" }, ctxFor(t))).toEqual({ skip: false, mode: "build", reason: "" });
  });

  test("another project's deploy does not replace it", async () => {
    const t = testDb();
    project(t, "p1");
    project(t, "p2");
    deploy(t, "d1", "p1", 1);
    deploy(t, "d2", "p2", 2);
    expect((await start({ deploy_id: "d1" }, ctxFor(t))).skip).toBe(false);
  });

  test("a deploy taken twice (a replayed job) runs once", async () => {
    const t = testDb();
    project(t, "p1");
    deploy(t, "d1", "p1", 1);
    expect((await start({ deploy_id: "d1" }, ctxFor(t))).skip).toBe(false);
    expect(await start({ deploy_id: "d1" }, ctxFor(t))).toEqual({ skip: true, mode: "none", reason: "the deploy is already building" });
  });

  test("a rollback runs as a rollback", async () => {
    const t = testDb();
    project(t, "p1");
    deploy(t, "d1", "p1", 1, { kind: "rollback" });
    expect((await start({ deploy_id: "d1" }, ctxFor(t))).mode).toBe("rollback");
  });

  test("a building deploy stops when a newer one is queued; a released one goes on", async () => {
    const t = testDb();
    project(t, "p1");
    deploy(t, "d1", "p1", 1, { status: "building" });
    deploy(t, "d2", "p1", 2, { status: "starting" });
    deploy(t, "d3", "p1", 3);
    expect(await activeDeploy(ctxFor(t), "d1")).toBeNull();
    expect(status(t, "d1")).toBe("superseded");
    expect((await activeDeploy(ctxFor(t), "d2"))?.id).toBe("d2");
    expect(status(t, "d2")).toBe("starting");
  });
});
