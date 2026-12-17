type Input = {
  actor: string;
  project_id: string;
  apply_pending?: boolean;
  kind?: string;
  sha?: string;
  message?: string;
};

// cloud_deploys.settings_json: the row versions a deploy uses, never their values.
type Settings = {
  branch: string;
  root_dir: string;
  plan: string;
  region: string;
  env: { key: string; kind: string; version: number }[];
  connections: { name: string; fields: string[]; version: number }[];
};
type Statement = { sql: string; params: unknown[]; expect?: { rows: number } };

const KINDS = ["push", "manual", "cli"];
// What the first-deploy screen shows before the deploy job (block E) moves the phases along.
const PHASES = ["build", "start", "live"].map((name) => ({ name, status: "pending", started_at: null, finished_at: null }));

function fail(code: string, message: string): never {
  throw Object.assign(new Error(message), { code });
}

const hex = () => crypto.randomUUID().replaceAll("-", "");

// Staged edits on top of the last deploy's settings: each changed name gets a new row version,
// so the rows an older deploy uses stay for its rollback.
function applyPending(base: Settings, pending: any, versions: Map<string, number>, pid: string) {
  const writes: Statement[] = [];
  const env = new Map(base.env.map((e) => [e.key, e]));
  for (const [key, v] of Object.entries<any>(pending.env ?? {})) {
    if (v === null) {
      env.delete(key);
      continue;
    }
    const version = (versions.get(`env:${key}`) ?? 0) + 1;
    writes.push({
      sql: "INSERT INTO cloud_env (project_id, key, kind, value_sealed, version) VALUES ($1, $2, $3, $4, $5)",
      params: [pid, key, v.kind, v.value_sealed, version],
    });
    env.set(key, { key, kind: v.kind, version });
  }
  const conns = new Map(base.connections.map((c) => [c.name, c]));
  for (const [name, v] of Object.entries<any>(pending.connections ?? {})) {
    if (v === null) {
      conns.delete(name);
      continue;
    }
    const version = (versions.get(`conn:${name}`) ?? 0) + 1;
    writes.push({
      sql: "INSERT INTO cloud_connections (project_id, name, fields_sealed, version) VALUES ($1, $2, $3, $4)",
      params: [pid, name, v.fields_sealed, version],
    });
    conns.set(name, { name, fields: v.fields, version });
  }
  const settings: Settings = {
    branch: pending.branch ?? base.branch,
    root_dir: pending.root_dir ?? base.root_dir,
    plan: pending.plan ?? base.plan,
    region: base.region,
    env: [...env.values()].sort((a, b) => a.key.localeCompare(b.key)),
    connections: [...conns.values()].sort((a, b) => a.name.localeCompare(b.name)),
  };
  return { settings, writes };
}

export default async function execute(input: Input, ctx: any) {
  const kind = input.kind ?? "manual";
  if (!KINDS.includes(kind)) fail("invalid_input", `kind must be one of ${KINDS.join(", ")}.`);
  const pid = input.project_id;
  const [projects, last, versions] = await ctx.sql([
    { sql: "SELECT branch, root_dir, tier, region, pending_json FROM cloud_projects WHERE id = $1", params: [pid] },
    { sql: "SELECT n, settings_json FROM cloud_deploys WHERE project_id = $1 ORDER BY n DESC LIMIT 1", params: [pid] },
    {
      sql: "SELECT 'env' AS t, key AS name, MAX(version) AS v FROM cloud_env WHERE project_id = $1 GROUP BY key UNION ALL SELECT 'conn' AS t, name, MAX(version) AS v FROM cloud_connections WHERE project_id = $1 GROUP BY name",
      params: [pid],
    },
  ]);
  const p = projects.rows[0];
  if (!p) fail("not_found", "No such project.");
  const prev = last.rows[0];
  const base: Settings = prev
    ? JSON.parse(prev.settings_json)
    : { branch: p.branch, root_dir: p.root_dir, plan: p.tier, region: p.region, env: [], connections: [] };
  const pending = input.apply_pending === true && p.pending_json ? JSON.parse(p.pending_json) : null;
  const vmap = new Map<string, number>(versions.rows.map((r: any) => [`${r.t}:${r.name}`, Number(r.v)]));
  const { settings, writes } = pending ? applyPending(base, pending, vmap, pid) : { settings: base, writes: [] as Statement[] };
  if (pending) {
    writes.push({
      // Compare-and-set, so an edit staged meanwhile is not cleared unapplied.
      sql: "UPDATE cloud_projects SET branch = $1, root_dir = $2, tier = $3, pending_json = NULL WHERE id = $4 AND pending_json = $5",
      params: [settings.branch, settings.root_dir, settings.plan, pid, p.pending_json],
      expect: { rows: 1 },
    });
  }

  const id = `dep_${hex().slice(0, 16)}`;
  const n = Number(prev?.n ?? 0) + 1;
  const at = new Date().toISOString();
  writes.push(
    {
      sql: "INSERT INTO cloud_deploys (id, project_id, n, kind, sha, message, branch, status, phases_json, settings_json, created_at) VALUES ($1, $2, $3, $4, $5, $6, $7, 'queued', $8, $9, $10)",
      params: [id, pid, n, kind, input.sha ?? null, input.message ?? null, settings.branch, JSON.stringify(PHASES), JSON.stringify(settings), at],
    },
    {
      // The host's queue table: a workflow with trigger { queue: { name: "deploys" } } gets the
      // payload as request.body. The job id follows the deploy id, so one deploy is one job.
      sql: "INSERT INTO blok_dispatch (id, queue, payload_json, status, claimed_by, lease_until_ms, attempts, created_at_ms) VALUES ($1, 'deploys', $2, 'pending', NULL, NULL, 0, $3)",
      params: [`job_${id}`, JSON.stringify({ deploy_id: id }), Date.now()],
    },
    {
      sql: "INSERT INTO cloud_audit (id, at, actor, action, object, data_json) VALUES ($1, $2, $3, $4, $5, $6)",
      params: [`aud_${hex()}`, at, input.actor, "deploy.create", id, JSON.stringify({ project_id: pid, n, kind, apply_pending: pending !== null })],
    },
  );
  try {
    await ctx.sql(writes);
  } catch (err: any) {
    if (err?.code === "sql_expect_failed") fail("pending_changed", "The staged settings changed meanwhile; deploy again.");
    throw err;
  }
  return { deploy_id: id, n };
}
