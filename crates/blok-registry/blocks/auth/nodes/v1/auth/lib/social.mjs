// @blok/auth shared code of --with social (module auth/lib@1): Google and GitHub, side by side.
// The `social` connection holds the app's own clients, `google.clientId`, `google.clientSecret`,
// `github.clientId`, `github.clientSecret`. BLOK Cloud may give `test.url`, `test.clientId`,
// `test.clientSecret` and `test.providers` instead: its test sign-in, for a provider with no client
// of the app's own. Either way a person is the provider's own number for them, so moving from the
// test sign-in to the app's own client keeps every user.
import { fail, isLocalPath, newSecret, nowSeconds, oidcJson, sha256 } from "./lib.mjs";

export { isLocalPath };

export const PENDING_TTL_SECONDS = 15 * 60;

const PROVIDERS = {
  google: {
    issuer: "https://accounts.google.com",
    authorize: "https://accounts.google.com/o/oauth2/v2/auth",
    token: "https://oauth2.googleapis.com/token",
    jwks: "https://www.googleapis.com/oauth2/v3/certs",
    scopes: "openid email profile",
  },
  github: {
    issuer: "https://github.com",
    authorize: "https://github.com/login/oauth/authorize",
    token: "https://github.com/login/oauth/access_token",
    api: "https://api.github.com",
    // A GitHub App ignores these: its permission "Email addresses: read" says it.
    scopes: "read:user user:email",
  },
};
export const PROVIDER_NAMES = Object.keys(PROVIDERS);

const isUrl = (value) => /^https?:\/\/[^\s/?#]+/.test(value);
const trimmed = (value) => String(value ?? "").trim().replace(/\/+$/, "");

/** A stand-in's endpoints under `base`: a fake provider in a test, or a GitHub Enterprise Server. */
function endpointsAt(name, base) {
  if (name === "google") return { issuer: base, authorize: `${base}/authorize`, token: `${base}/token`, jwks: `${base}/jwks` };
  return { issuer: base, authorize: `${base}/login/oauth/authorize`, token: `${base}/login/oauth/access_token`, api: `${base}/api/v3` };
}

/** The mode `name` runs in with this connection: `own` client, BLOK Cloud's `test` sign-in, or null. */
export function modeOf(ctx, name) {
  const conn = ctx?.connections?.social ?? {};
  if (conn[`${name}.clientId`] && conn[`${name}.clientSecret`]) return "own";
  const offered = String(conn["test.providers"] ?? "").split(/[\s,]+/);
  return conn["test.url"] && conn["test.clientId"] && conn["test.clientSecret"] && offered.includes(name) ? "test" : null;
}

/**
 * This app's own address: `publicUrl` (BLOK_PUBLIC_URL), or the request's host when that is this very
 * computer (`blokctl dev`). Any other Host header is the caller's word, and is not believed.
 */
export function siteOf(input) {
  const own = trimmed(input.publicUrl);
  if (own) return isUrl(own) ? own : null;
  const host = String(input.host ?? "").toLowerCase();
  return /^(localhost|127\.0\.0\.1|\[::1\])(:\d{1,5})?$/.test(host) ? `http://${host}` : null;
}

/** Everything a sign-in with `name` needs, checked. */
export function socialConfig(ctx, input) {
  const name = String(input.provider ?? "");
  if (!Object.hasOwn(PROVIDERS, name)) fail("unknown_provider", "Sign in with google or github.");
  const mode = modeOf(ctx, name);
  if (!mode) fail("unknown_provider", `Sign-in with ${name} is not on in this app: give the social connection ${name}.clientId and ${name}.clientSecret.`);
  const site = siteOf(input);
  if (!site) fail("social_not_configured", "Set BLOK_PUBLIC_URL to the address people open this app at.");
  const conn = ctx.connections.social;
  const base = trimmed(conn[`${name}.baseUrl`]);
  if (base && !isUrl(base)) fail("social_not_configured", `${name}.baseUrl is not a web address.`);
  const at = { ...PROVIDERS[name], ...(base ? endpointsAt(name, base) : {}) };
  const redirectUri = `${site}/auth/social/${name}/callback`;
  const from = mode === "own" ? name : "test";
  const client = { clientId: String(conn[`${from}.clientId`]), clientSecret: String(conn[`${from}.clientSecret`]) };
  if (mode === "own") return { name, mode, ...at, authority: at.issuer, redirectUri, ...client };
  const url = trimmed(conn["test.url"]);
  if (!isUrl(url)) fail("social_not_configured", "test.url is not a web address.");
  return { name, mode, ...at, authority: url, authorize: `${url}/authorize`, token: `${url}/token`, redirectUri, ...client };
}

/** What blok_auth_oidc_states keeps as the provider of a sign-in started here: never one auth/oidc-exchange@1 takes. */
export const stateProvider = (cfg) => `social:${cfg.name}`;

/** A path of this site to come back to, or null. */
export function returnPath(value) {
  if (value == null || value === "") return null;
  const path = String(value);
  if (!isLocalPath(path) || path.length > 512) fail("invalid_input", "returnTo must be a path of this site, starting with a single /.");
  return path;
}

/**
 * A provider's JSON answer under this feature's own error codes. The text of the error names the
 * provider's code at most: never the client secret, the code or a token.
 */
export async function askProvider(cfg, url, init) {
  try {
    return await oidcJson(url, init);
  } catch (err) {
    if (err?.code === "oidc_refused") fail("social_refused", `${cfg.name} refused this sign-in.`);
    if (err?.code === "oidc_unreachable") fail("social_unreachable", `${cfg.name} did not answer; try again.`);
    throw err;
  }
}

/** Holds a checked identity until its e-mail is proved; answers the token, of which only the hash is kept. */
export async function openSocialPending(ctx, { provider, issuer, subject, email, returnTo }) {
  const token = newSecret("sp_");
  const now = nowSeconds(ctx);
  await ctx.sql(
    "INSERT INTO blok_auth_social_pending (token_hash, provider, issuer, subject, email, email_fixed, return_to, expires_at, created_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    [sha256(token), provider, issuer, subject, email, email ? 1 : 0, returnTo, now + PENDING_TTL_SECONDS, now],
  );
  return token;
}

/** The live pending sign-in of `token` (`invalid_pending` else). */
export async function socialPending(ctx, token) {
  const { rows } = await ctx.sql(
    "SELECT token_hash, provider, issuer, subject, email, email_fixed, return_to FROM blok_auth_social_pending WHERE token_hash = $1 AND used_at IS NULL AND expires_at > $2",
    [sha256(String(token ?? "")), nowSeconds(ctx)],
  );
  if (!rows[0]) fail("invalid_pending", "This sign-in expired or was finished; start again.");
  return rows[0];
}

export async function linkedUserId(ctx, issuer, subject) {
  const { rows } = await ctx.sql("SELECT user_id FROM blok_auth_identities WHERE issuer = $1 AND subject = $2", [issuer, subject]);
  return rows[0]?.user_id ?? null;
}

/** Links an identity to `user`; of two sign-ins linking it at once to two users, the second is refused. */
export async function linkIdentity(ctx, { issuer, subject, email }, user) {
  await ctx.sql(
    "INSERT INTO blok_auth_identities (issuer, subject, user_id, email, created_at) VALUES ($1, $2, $3, $4, $5) ON CONFLICT (issuer, subject) DO NOTHING",
    [issuer, subject, user.id, email, nowSeconds(ctx)],
  );
  if ((await linkedUserId(ctx, issuer, subject)) !== user.id) fail("invalid_identity", "This account was just linked to another user; start again.");
}
