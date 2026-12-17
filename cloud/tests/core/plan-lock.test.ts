import { expect, test } from "bun:test";
import stage from "../../nodes/v1/core/pending-stage/pending-stage.ts";

// ctx.sql answering the project row; the staged write (a statement list) succeeds.
const ctx = (current_deploy_id: string | null) => ({
  sql: async (text: unknown) => (Array.isArray(text) ? { rows: [] } : { rows: [{ pending_json: null, tier: "hibernate", current_deploy_id }] }),
});

test("a deployed project keeps its plan; a new one may still change it", async () => {
  const input = { actor: "usr_owner", project_id: "prj_1", plan: "always_on" };
  await expect(stage(input, ctx("dep_1"))).rejects.toMatchObject({ code: "plan_change_unsupported" });
  expect(await stage(input, ctx(null))).toEqual({ project_id: "prj_1" });
  expect(await stage({ ...input, plan: "hibernate" }, ctx("dep_1"))).toEqual({ project_id: "prj_1" });
});
