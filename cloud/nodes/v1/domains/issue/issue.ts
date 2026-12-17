import { clock } from "../../../../lib/azure/arm.ts";
import { bindDomain, certificateStatus, createManagedCertificate } from "../../../../lib/azure/domains.ts";
import { appName, useAzure } from "../../../../lib/wiring/context.ts";
import { fail } from "../../../../lib/wiring/deploy.ts";

const ISSUE_MS = 20 * 60_000;

/**
 * Asks for the managed certificate, waits for it, binds it: active, or failed with Azure's
 * reason. Reads only (the wait takes minutes); domains/record stores the answer.
 */
export default async function execute(input: { project_id: string; host: string }, ctx: any) {
  const { rows } = await ctx.sql(
    "SELECT d.host, d.status, p.slug FROM cloud_domains d JOIN cloud_projects p ON p.id = d.project_id WHERE d.host = $1 AND d.project_id = $2",
    [input.host, input.project_id],
  );
  const d = rows[0];
  if (!d || d.status !== "issuing") return { from: "", status: "", error: "", cert_id: "" };
  const app = appName(d.slug);
  let certId = "";
  try {
    useAzure(ctx);
    certId = await createManagedCertificate(app, d.host);
    for (const started = clock.now(); ; await clock.sleep(15_000)) {
      const cert = await certificateStatus(d.host);
      if (cert.state === "Succeeded") break;
      if (["Failed", "Canceled", "DeleteFailed"].includes(cert.state)) fail("issue_failed", cert.error || `The certificate ended ${cert.state}.`);
      if (clock.now() - started > ISSUE_MS) fail("issue_failed", "The certificate was not issued within 20 minutes.");
    }
    await bindDomain(app, d.host, certId);
    return { from: "issuing", status: "active", error: "", cert_id: certId };
  } catch (e: any) {
    return { from: "issuing", status: "failed", error: String(e?.message ?? e).slice(0, 500), cert_id: certId };
  }
}
