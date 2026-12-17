import { domainRecords } from "../../../../lib/azure/domains.ts";
import { appName, audit, useAzure } from "../../../../lib/wiring/context.ts";
import { fail } from "../../../../lib/wiring/deploy.ts";

const HOST = /^(?=.{4,253}$)([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}$/;

export const view = (r: any) => ({
  host: r.host,
  status: r.status,
  cname: { name: r.host, value: r.cname_target ?? "" },
  txt: { name: r.txt_name ?? "", value: r.txt_value ?? "" },
  error: r.error ?? null,
});

/** Adds a custom domain to an Always-on project and answers the DNS records to create. */
export default async function execute(input: { actor: string; project_id: string; host?: string }, ctx: any) {
  const host = String(input.host ?? "").trim().toLowerCase().replace(/\.$/, "");
  if (!HOST.test(host)) fail("invalid_input", "host must be a hostname such as app.example.com.");
  const [projects, existing] = await ctx.sql([
    { sql: "SELECT slug, tier, current_deploy_id FROM cloud_projects WHERE id = $1", params: [input.project_id] },
    { sql: "SELECT * FROM cloud_domains WHERE host = $1", params: [host] },
  ]);
  const p = projects.rows[0];
  if (!p) fail("not_found", "No such project.");
  if (p.tier !== "always_on") fail("plan_required", "Custom domains need the Always-on plan.");
  const had = existing.rows[0];
  if (had && had.project_id !== input.project_id) fail("host_taken", `${host} belongs to another project.`);
  if (had) return view(had);
  if (!p.current_deploy_id) fail("not_deployed", "Deploy the project before adding a domain.");
  useAzure(ctx);
  const records = await domainRecords(appName(p.slug), host);
  const at = new Date().toISOString();
  await ctx.sql([
    {
      sql: `INSERT INTO cloud_domains (host, project_id, status, cname_target, txt_name, txt_value, cert_id, error, created_at)
            VALUES ($1, $2, 'pending_dns', $3, $4, $5, NULL, NULL, $6)`,
      params: [host, input.project_id, records.cname.value, records.txt.name, records.txt.value, at],
    },
    audit(input.actor, "domain.add", host, { project_id: input.project_id }),
  ]);
  return view({ host, status: "pending_dns", cname_target: records.cname.value, txt_name: records.txt.name, txt_value: records.txt.value });
}
