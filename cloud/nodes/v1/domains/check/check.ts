import { checkHostname } from "../../../../lib/azure/domains.ts";
import { appName, useAzure } from "../../../../lib/wiring/context.ts";

const setStatus = (ctx: any, host: string, status: string, error: string | null) =>
  ctx.sql("UPDATE cloud_domains SET status = $1, error = $2 WHERE host = $3", [status, error, host]);

/** Azure's DNS check of the host: issuing when the TXT and CNAME records are right, else pending_dns with what is missing. */
export default async function execute(input: { project_id: string; host: string }, ctx: any) {
  const { rows } = await ctx.sql(
    "SELECT d.host, d.status, d.cname_target, d.txt_name, p.slug FROM cloud_domains d JOIN cloud_projects p ON p.id = d.project_id WHERE d.host = $1 AND d.project_id = $2",
    [input.host, input.project_id],
  );
  const d = rows[0];
  if (!d || d.status !== "verifying") return { ok: false };
  try {
    useAzure(ctx);
    const a = await checkHostname(appName(d.slug), d.host);
    const problems: string[] = [];
    if (a.customDomainVerificationTest !== "Passed") problems.push(a.customDomainVerificationFailureInfo?.message || `TXT ${d.txt_name} is missing or wrong`);
    if (!(a.cNameRecords ?? []).some((c) => c.toLowerCase().replace(/\.$/, "") === d.cname_target)) problems.push(`CNAME ${d.host} → ${d.cname_target} is missing`);
    if (a.hasConflictOnManagedEnvironment) problems.push("another app already serves this host");
    if (problems.length) {
      await setStatus(ctx, d.host, "pending_dns", problems.join("; "));
      return { ok: false };
    }
    await setStatus(ctx, d.host, "issuing", null);
    return { ok: true };
  } catch (e: any) {
    await setStatus(ctx, d.host, "failed", String(e?.message ?? e).slice(0, 500));
    return { ok: false };
  }
}
