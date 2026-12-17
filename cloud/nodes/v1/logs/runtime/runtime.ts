import { ArmError } from "../../../../lib/azure/arm.ts";
import { type LogLine, readAppLogs } from "../../../../lib/azure/logs.ts";
import { appName, useAzure } from "../../../../lib/wiring/context.ts";
import { fail, logLevel } from "../../../../lib/wiring/deploy.ts";

type Input = { project_id: string; after?: string; q?: string; level?: string };

/** The app's console lines after `after` (an RFC 3339 time), filtered by text and level; empty while asleep. */
export default async function execute(input: Input, ctx: any) {
  const { rows } = await ctx.sql(
    "SELECT p.slug, p.tier, d.revision FROM cloud_projects p LEFT JOIN cloud_deploys d ON d.id = p.current_deploy_id WHERE p.id = $1",
    [input.project_id],
  );
  const p = rows[0];
  if (!p) fail("not_found", "No such project.");
  const after = String(input.after ?? "");
  if (!p.revision) return { lines: [], next: after };
  useAzure(ctx);
  let read: LogLine[] = [];
  try {
    // Always-on runs several revisions: read the live one. Hibernate has one, the latest.
    read = await readAppLogs(appName(p.slug), { tailLines: 300, revision: p.tier === "always_on" ? p.revision : undefined });
  } catch (e) {
    if (!(e instanceof ArmError && e.status === 404)) throw e;
  }
  const fresh = read.filter((l) => l.at > after);
  const q = String(input.q ?? "").toLowerCase();
  const lines = fresh
    .map((l) => {
      const level = logLevel(l.text);
      return { t: l.at, level: level === "debug" ? "info" : level, source: l.stream, text: l.text, replica: l.replica };
    })
    .filter((l) => (!q || l.text.toLowerCase().includes(q)) && (input.level !== "warn" || l.level !== "info"));
  return { lines, next: fresh.at(-1)?.at ?? after };
}
