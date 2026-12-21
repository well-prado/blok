// Official @blok/auth OpenID Connect provider, signing-key rotation (adapter: {{ADAPTER}}).
// Run daily by a cron. A day before the current key is periodDays old, a `next` key is made and
// published in the JWKS; once it has been published a day (longer than any verifier's cache) and
// the period is over, it signs and the old one is `retired`: still published for the longest
// token it signed plus a margin, then deleted. Tokens already given keep verifying throughout and
// refresh tokens are rows, so no one is signed out. force starts a rotation now (it still waits
// the day before the new key signs).
import { nowSeconds } from "../lib/lib.mjs";
import {
  KEY_LEAD_SECONDS, KEY_RETIRE_MARGIN_SECONDS, ROTATION_DAYS, TOKEN_TTL_SECONDS, createKey, oauthConfig, signingKey,
} from "../lib/oauth.mjs";

async function byState(ctx, state) {
  return (await ctx.sql("SELECT kid, created_at, activated_at FROM blok_oauth_keys WHERE state = $1 ORDER BY created_at DESC", [state])).rows;
}

export default async function execute(input, ctx) {
  const cfg = oauthConfig(ctx);
  const now = nowSeconds(ctx);
  const period = Math.max(2, Number(input.periodDays) || ROTATION_DAYS) * 24 * 60 * 60;
  const changes = [];
  await signingKey(ctx, cfg, now);
  const current = (await byState(ctx, "current"))[0];
  let next = (await byState(ctx, "next"))[0];
  const due = Number(current.activated_at) + period;
  if (!next && (input.force === true || now >= due - KEY_LEAD_SECONDS)) {
    await createKey(ctx, cfg, "next", now);
    next = (await byState(ctx, "next"))[0];
    changes.push(`published ${next.kid}`);
  }
  if (next && now - Number(next.created_at) >= KEY_LEAD_SECONDS && (input.force === true || now >= due)) {
    await ctx.sql([
      { sql: "UPDATE blok_oauth_keys SET state = 'retired', retire_after = $1 WHERE kid = $2 AND state = 'current'", params: [now + TOKEN_TTL_SECONDS + KEY_RETIRE_MARGIN_SECONDS, current.kid] },
      { sql: "UPDATE blok_oauth_keys SET state = 'current', activated_at = $1 WHERE kid = $2 AND state = 'next'", params: [now, next.kid], expect: { rows: 1 } },
    ]);
    changes.push(`activated ${next.kid}`, `retired ${current.kid}`);
  }
  const { rowsAffected: removed } = await ctx.sql("DELETE FROM blok_oauth_keys WHERE state = 'retired' AND retire_after <= $1", [now]);
  if (removed > 0) changes.push(`removed ${removed}`);
  const kids = async (state) => (await byState(ctx, state)).map((r) => r.kid);
  return { current: (await kids("current"))[0], next: (await kids("next"))[0] ?? null, retired: await kids("retired"), changes };
}
