import { openSecret } from "../../../../lib/envelope.ts";
import { loadKey, seal } from "../../../../lib/seal.ts";

type Input = {
  actor: string;
  project_id: string;
  discard?: boolean;
  branch?: string;
  root_dir?: string;
  plan?: string;
  env?: { key: string; kind?: string; value?: string; remove?: boolean }[];
  connections?: Record<string, Record<string, string> | null>;
};

// pending_json: { branch?, root_dir?, plan?, env?: { KEY: { kind, value_sealed } | null },
// connections?: { name: { fields: [names], fields_sealed } | null } }; null removes.
type Pending = Record<string, any>;

const KINDS = ["variable", "public", "secret"];
const PLANS = ["hibernate", "always_on"];

function fail(code: string, message: string): never {
  throw Object.assign(new Error(message), { code });
}

function stageFields(pending: Pending, input: Input, project: { tier: string; current_deploy_id: string | null }) {
  if (input.branch !== undefined) {
    if (!/^[A-Za-z0-9._\/-]{1,255}$/.test(input.branch) || input.branch.includes("..")) fail("invalid_input", "Invalid branch name.");
    pending.branch = input.branch;
  }
  if (input.root_dir !== undefined) {
    const dir = input.root_dir.replace(/^\.\//, "");
    if (!/^[A-Za-z0-9._\/-]*$/.test(dir) || dir.startsWith("/") || dir.split("/").includes("..")) {
      fail("invalid_input", "root_dir must be a path inside the repository.");
    }
    pending.root_dir = dir;
  }
  if (input.plan !== undefined) {
    if (!PLANS.includes(input.plan)) fail("invalid_input", `plan must be one of ${PLANS.join(", ")}.`);
    // Its database and environment were made for its plan (build/start refuses the move too).
    if (input.plan !== project.tier && project.current_deploy_id) {
      fail("plan_change_unsupported", "A deployed project keeps its plan for now; create a new project to use the other one.");
    }
    pending.plan = input.plan;
  }
}

type Open = (value: string) => Promise<string>;

async function stageEnv(pending: Pending, env: NonNullable<Input["env"]>, key: () => Promise<CryptoKey>, open: Open) {
  pending.env ??= {};
  for (const e of env) {
    if (typeof e?.key !== "string" || !/^[A-Za-z_][A-Za-z0-9_]{0,254}$/.test(e.key)) fail("invalid_input", `Invalid variable name "${e?.key}".`);
    if (e.remove === true) {
      pending.env[e.key] = null;
      continue;
    }
    const kind = e.kind ?? "variable";
    if (!KINDS.includes(kind)) fail("invalid_input", `kind must be one of ${KINDS.join(", ")}.`);
    if (typeof e.value !== "string") fail("invalid_input", `Variable "${e.key}" needs a string value.`);
    const value = kind === "secret" ? await open(e.value) : e.value;
    pending.env[e.key] = { kind, value_sealed: await seal(await key(), value) };
  }
}

async function stageConnections(pending: Pending, conns: NonNullable<Input["connections"]>, key: () => Promise<CryptoKey>, open: Open) {
  pending.connections ??= {};
  for (const [name, fields] of Object.entries(conns)) {
    if (!/^[A-Za-z0-9][A-Za-z0-9_-]{0,62}$/.test(name)) fail("invalid_input", `Invalid connection name "${name}".`);
    if (fields === null) {
      pending.connections[name] = null;
      continue;
    }
    const values = fields && typeof fields === "object" && !Array.isArray(fields) ? Object.values(fields) : [];
    if (!values.length || values.some((v) => typeof v !== "string")) {
      fail("invalid_input", `Connection "${name}" needs an object of string fields.`);
    }
    const opened: Record<string, string> = {};
    for (const [field, v] of Object.entries(fields)) opened[field] = await open(v);
    pending.connections[name] = { fields: Object.keys(fields).sort(), fields_sealed: await seal(await key(), JSON.stringify(opened)) };
  }
}

export default async function execute(input: Input, ctx: any) {
  const { rows } = await ctx.sql("SELECT pending_json, tier, current_deploy_id FROM cloud_projects WHERE id = $1", [input.project_id]);
  if (!rows[0]) fail("not_found", "No such project.");
  const before: string = rows[0].pending_json ?? "";
  const pending: Pending = input.discard || !before ? {} : JSON.parse(before);
  let rootKey: Promise<CryptoKey> | undefined;
  const key = () => (rootKey ??= loadKey(ctx.connections?.["root-key"]));

  stageFields(pending, input, rows[0]);
  const open: Open = (v) => openSecret(v, ctx, key);
  if (input.env !== undefined) await stageEnv(pending, input.env, key, open);
  if (input.connections !== undefined) {
    if (input.connections === null || Array.isArray(input.connections)) fail("invalid_input", "connections must be an object.");
    await stageConnections(pending, input.connections, key, open);
  }

  const after = Object.keys(pending).length ? JSON.stringify(pending) : null;
  const changes = {
    discard: input.discard === true,
    fields: ["branch", "root_dir", "plan"].filter((f) => (input as any)[f] !== undefined),
    env: (input.env ?? []).map((e) => e.key),
    connections: Object.keys(input.connections ?? {}),
  };
  try {
    await ctx.sql([
      {
        // Compare-and-set: a concurrent edit makes this touch no row, and the list rolls back.
        sql: "UPDATE cloud_projects SET pending_json = $1 WHERE id = $2 AND COALESCE(pending_json, '') = $3",
        params: [after, input.project_id, before],
        expect: { rows: 1 },
      },
      {
        sql: "INSERT INTO cloud_audit (id, at, actor, action, object, data_json) VALUES ($1, $2, $3, $4, $5, $6)",
        params: [
          `aud_${crypto.randomUUID().replaceAll("-", "")}`,
          new Date().toISOString(),
          input.actor,
          after === null && changes.discard ? "settings.discard" : "settings.stage",
          input.project_id,
          JSON.stringify(changes),
        ],
      },
    ]);
  } catch (err: any) {
    if (err?.code === "sql_expect_failed") fail("pending_changed", "The staged settings changed meanwhile; read them again.");
    throw err;
  }
  return { project_id: input.project_id };
}
