import { loadKey, unseal } from "../../../../lib/seal.ts";

function fail(code: string, message: string): never {
  throw Object.assign(new Error(message), { code });
}

export default async function execute(input: { project_id: string }, ctx: any) {
  const pid = input.project_id;
  const [projects, last, values, hosts] = await ctx.sql([
    { sql: "SELECT branch, root_dir, tier, region, pending_json FROM cloud_projects WHERE id = $1", params: [pid] },
    { sql: "SELECT settings_json FROM cloud_deploys WHERE project_id = $1 ORDER BY n DESC LIMIT 1", params: [pid] },
    // Secrets are never read here, so they cannot leak into the answer.
    { sql: "SELECT key, version, value_sealed FROM cloud_env WHERE project_id = $1 AND kind <> 'secret'", params: [pid] },
    { sql: "SELECT host, status, cname_target, txt_name, txt_value, error FROM cloud_domains WHERE project_id = $1 ORDER BY host", params: [pid] },
  ]);
  const domains = hosts.rows.map((d: any) => ({
    host: d.host,
    status: d.status,
    cname: { name: d.host, value: d.cname_target ?? "" },
    txt: { name: d.txt_name ?? "", value: d.txt_value ?? "" },
    error: d.error ?? null,
  }));
  const p = projects.rows[0];
  if (!p) fail("not_found", "No such project.");
  const s = last.rows[0]
    ? JSON.parse(last.rows[0].settings_json)
    : { branch: p.branch, root_dir: p.root_dir, plan: p.tier, region: p.region, env: [], connections: [] };
  const sealed = new Map(values.rows.map((r: any) => [`${r.key}:${r.version}`, r.value_sealed]));
  let rootKey: Promise<CryptoKey> | undefined;
  const open = async (v: string) => unseal(await (rootKey ??= loadKey(ctx.connections?.["root-key"])), v);

  const env = await Promise.all(
    s.env.map(async (e: any) =>
      e.kind === "secret"
        ? { key: e.key, kind: e.kind, set: true }
        : { key: e.key, kind: e.kind, value: await open(String(sealed.get(`${e.key}:${e.version}`))) },
    ),
  );
  const connections = s.connections.map((c: any) => ({ name: c.name, fields: c.fields, set: true }));

  let pending = null;
  if (p.pending_json) {
    const staged = JSON.parse(p.pending_json);
    pending = {
      ...Object.fromEntries(["branch", "root_dir", "plan"].filter((f) => f in staged).map((f) => [f, staged[f]])),
      env: await Promise.all(
        Object.entries<any>(staged.env ?? {}).map(async ([key, v]) =>
          v === null
            ? { key, remove: true }
            : v.kind === "secret"
              ? { key, kind: v.kind, set: true }
              : { key, kind: v.kind, value: await open(v.value_sealed) },
        ),
      ),
      connections: Object.entries<any>(staged.connections ?? {}).map(([name, v]) =>
        v === null ? { name, remove: true } : { name, fields: v.fields, set: true },
      ),
    };
  }
  return { project_id: pid, branch: s.branch, root_dir: s.root_dir, plan: s.plan, region: s.region, env, connections, domains, pending };
}
