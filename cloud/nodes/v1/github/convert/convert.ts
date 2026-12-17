import { installUrl } from "../../../../lib/github/app.ts";
import { convertManifestCode } from "../../../../lib/github/manifest.ts";
import { seal } from "../../../../lib/seal.ts";
import { audit, rootKey } from "../../../../lib/wiring/context.ts";
import { fail } from "../../../../lib/wiring/deploy.ts";

const STATE_TTL_MS = 3_600_000;

/** Spends the manifest state, trades GitHub's code for the new App, and seals its key and webhook secret. */
export default async function execute(input: { actor: string; code?: string; state?: string }, ctx: any) {
  if (typeof input.code !== "string" || !input.code || typeof input.state !== "string" || !input.state) {
    fail("invalid_input", "code and state are required.");
  }
  try {
    await ctx.sql([
      {
        sql: "DELETE FROM cloud_github_states WHERE state = $1 AND created_at >= $2",
        params: [input.state, new Date(Date.now() - STATE_TTL_MS).toISOString()],
        expect: { rows: 1 },
      },
    ]);
  } catch (e: any) {
    if (e?.code === "sql_expect_failed") fail("state_invalid", "The GitHub App setup expired or was already used; start again.");
    throw e;
  }
  const app = await convertManifestCode(input.code).catch((e) => fail("github_error", `GitHub refused the code: ${e.message}`));
  const key = await rootKey(ctx);
  await ctx.sql([
    {
      sql: `INSERT INTO cloud_github (id, app_id, slug, client_id, private_key_sealed, webhook_secret_sealed, created_at)
            VALUES (1, $1, $2, $3, $4, $5, $6)
            ON CONFLICT (id) DO UPDATE SET app_id = excluded.app_id, slug = excluded.slug, client_id = excluded.client_id,
              private_key_sealed = excluded.private_key_sealed, webhook_secret_sealed = excluded.webhook_secret_sealed,
              created_at = excluded.created_at`,
      params: [app.id, app.slug, app.client_id, await seal(key, app.pem), await seal(key, app.webhook_secret), new Date().toISOString()],
    },
    audit(input.actor, "github.connect", `github:${app.id}`, { slug: app.slug }),
  ]);
  return { app_slug: app.slug, install_url: installUrl(app.slug) };
}
