import { clock } from "../../../../lib/azure/arm.ts";
import { bindDomain, certificateStatus, createManagedCertificate } from "../../../../lib/azure/domains.ts";
import { appName, useAzure } from "../../../../lib/wiring/context.ts";
import { fail } from "../../../../lib/wiring/deploy.ts";

const ISSUE_MS = 20 * 60_000;

/** Asks for the managed certificate, waits for it, binds it: active, or failed with Azure's reason. */
export default async function execute(input: { project_id: string; host: string }, ctx: any) {
  const { rows } = await ctx.sql(
    "SELECT d.host, d.status, p.slug FROM cloud_domains d JOIN cloud_projects p ON p.id = d.project_id WHERE d.host = $1 AND d.project_id = $2",
    [input.host, input.project_id],
  );
  const d = rows[0];
  if (!d || d.status !== "issuing") return { ok: false };
  const app = appName(d.slug);
  try {
    useAzure(ctx);
    const certId = await createManagedCertificate(app, d.host);
    await ctx.sql("UPDATE cloud_domains SET cert_id = $1 WHERE host = $2", [certId, d.host]);
    for (const started = clock.now(); ; await clock.sleep(15_000)) {
      const cert = await certificateStatus(d.host);
      if (cert.state === "Succeeded") break;
      if (["Failed", "Canceled", "DeleteFailed"].includes(cert.state)) fail("issue_failed", cert.error || `The certificate ended ${cert.state}.`);
      if (clock.now() - started > ISSUE_MS) fail("issue_failed", "The certificate was not issued within 20 minutes.");
    }
    await bindDomain(app, d.host, certId);
    await ctx.sql("UPDATE cloud_domains SET status = 'active', error = NULL WHERE host = $1", [d.host]);
    return { ok: true };
  } catch (e: any) {
    await ctx.sql("UPDATE cloud_domains SET status = 'failed', error = $1 WHERE host = $2", [String(e?.message ?? e).slice(0, 500), d.host]);
    return { ok: false };
  }
}
