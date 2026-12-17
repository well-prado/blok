import { checkHostname } from "../../../../lib/azure/domains.ts";
import { appName, useAzure } from "../../../../lib/wiring/context.ts";

/**
 * Azure's DNS check of a verifying host: issuing when its TXT and CNAME records are right, else
 * pending_dns with what is missing. Reads only; domains/record stores the answer.
 */
export default async function execute(input: { project_id: string; host: string }, ctx: any) {
  const { rows } = await ctx.sql(
    "SELECT d.host, d.status, d.cname_target, d.txt_name, p.slug FROM cloud_domains d JOIN cloud_projects p ON p.id = d.project_id WHERE d.host = $1 AND d.project_id = $2",
    [input.host, input.project_id],
  );
  const d = rows[0];
  if (!d || d.status !== "verifying") return { ok: false, from: "", status: "", error: "" };
  try {
    useAzure(ctx);
    const a = await checkHostname(appName(d.slug), d.host);
    const problems: string[] = [];
    if (a.customDomainVerificationTest !== "Passed") problems.push(a.customDomainVerificationFailureInfo?.message || `TXT ${d.txt_name} is missing or wrong`);
    if (!(a.cNameRecords ?? []).some((c) => c.toLowerCase().replace(/\.$/, "") === d.cname_target)) problems.push(`CNAME ${d.host} → ${d.cname_target} is missing`);
    if (a.hasConflictOnManagedEnvironment) problems.push("another app already serves this host");
    if (problems.length) return { ok: false, from: "verifying", status: "pending_dns", error: problems.join("; ") };
    return { ok: true, from: "verifying", status: "issuing", error: "" };
  } catch (e: any) {
    return { ok: false, from: "verifying", status: "failed", error: String(e?.message ?? e).slice(0, 500) };
  }
}
