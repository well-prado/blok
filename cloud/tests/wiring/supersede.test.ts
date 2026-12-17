// One deploy of a project at a time (the queue `deploys` runs with concurrency 1), and the newest
// wins: a queued deploy that a newer one of the same project replaces is marked superseded and
// skipped, and so is one still building; one already released goes on to live.
import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { activeDeploy } from "../../lib/wiring/context.ts";
import start from "../../nodes/v1/build/start/start.ts";
import image from "../../nodes/v1/build/image/image.ts";
import { ctxFor, deploy, PG, project, testDb } from "./harness.ts";

const status = (t: ReturnType<typeof testDb>, id: string) => t.rows("SELECT status FROM cloud_deploys WHERE id = ?1", id)[0]?.status;

describe("one deploy of a project at a time, the newest wins", () => {
  test("the deploy job runs one job at a time", () => {
    const wf = JSON.parse(readFileSync(join(import.meta.dir, "../../workflows/v1/deploys/run/run.json"), "utf8"));
    expect(wf.trigger.queue).toEqual({ name: "deploys", concurrency: 1 });
  });

  test("start skips a queued deploy a newer one replaces, and marks it superseded", async () => {
    const t = testDb();
    project(t, "p1");
    deploy(t, "d1", "p1", 1);
    deploy(t, "d2", "p1", 2);
    expect((await start({ deploy_id: "d1" }, ctxFor(t, PG))).skip).toBe(true);
    expect(status(t, "d1")).toBe("superseded");
    expect(await start({ deploy_id: "d2" }, ctxFor(t, PG))).toEqual({ skip: false, mode: "build", reason: "" });
  });

  test("another project's deploy does not replace it", async () => {
    const t = testDb();
    project(t, "p1");
    project(t, "p2");
    deploy(t, "d1", "p1", 1);
    deploy(t, "d2", "p2", 2);
    expect((await start({ deploy_id: "d1" }, ctxFor(t, PG))).skip).toBe(false);
  });

  test("a deploy taken twice (a replayed job) runs once", async () => {
    const t = testDb();
    project(t, "p1");
    deploy(t, "d1", "p1", 1);
    expect((await start({ deploy_id: "d1" }, ctxFor(t, PG))).skip).toBe(false);
    expect(await start({ deploy_id: "d1" }, ctxFor(t, PG))).toEqual({ skip: true, mode: "none", reason: "the deploy is already building" });
  });

  test("while building: the long steps stop reading it, the next record marks it superseded", async () => {
    const t = testDb();
    project(t, "p1");
    deploy(t, "d1", "p1", 1, { status: "building" });
    deploy(t, "d2", "p1", 2);
    expect(await activeDeploy(ctxFor(t), "d1")).toBeNull();
    expect(status(t, "d1")).toBe("building"); // read only
    expect(await image({ deploy_id: "d1", stage: "built", image: "x" }, ctxFor(t))).toEqual({ recorded: false });
    expect(status(t, "d1")).toBe("superseded");
  });

  test("once released it goes on to live", async () => {
    const t = testDb();
    project(t, "p1");
    deploy(t, "d1", "p1", 1, { status: "starting" });
    deploy(t, "d2", "p1", 2);
    expect((await activeDeploy(ctxFor(t), "d1"))?.id).toBe("d1");
  });
});
