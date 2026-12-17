import { buildManifest, manifestFormAction } from "../../../../lib/github/manifest.ts";
import { hex } from "../../../../lib/wiring/context.ts";
import { fail } from "../../../../lib/wiring/deploy.ts";

const STATE_TTL_MS = 3_600_000;

/** The form the panel posts to GitHub to create the App, with a one-time state stored for the return. */
export default async function execute(input: { public_url?: string }, ctx: any) {
  const publicUrl = String(input.public_url ?? "").replace(/\/+$/, "");
  if (!/^https?:\/\/[^\s/]+/.test(publicUrl)) fail("public_url_missing", "Set BLOK_PUBLIC_URL to the control plane's own URL.");
  const state = hex(24);
  const now = Date.now();
  await ctx.sql([
    { sql: "DELETE FROM cloud_github_states WHERE created_at < $1", params: [new Date(now - STATE_TTL_MS).toISOString()] },
    { sql: "INSERT INTO cloud_github_states (state, created_at) VALUES ($1, $2)", params: [state, new Date(now).toISOString()] },
  ]);
  // GitHub App names are unique across GitHub, so each control plane's gets a random tail.
  const manifest = buildManifest({ publicUrl, name: `blok-cloud-${hex(3)}` });
  return { action: manifestFormAction(state), manifest: JSON.stringify(manifest) };
}
