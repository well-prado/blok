// @blok/auth shared code of --with social (module auth/lib@1): Google, GitHub and Apple, side by side.
// The `social` connection holds the app's own clients, `google.clientId`, `google.clientSecret`,
// `github.clientId`, `github.clientSecret`, and for Apple, which has no client secret but a key to sign
// one with, `apple.clientId` (the Services ID), `apple.teamId`, `apple.keyId` and `apple.privateKey` (the
// text of the .p8 file). BLOK Cloud may give `test.url`, `test.clientId`,
// `test.clientSecret` and `test.providers` instead: its test sign-in, for a provider with no client
// of the app's own. Either way a person is the provider's own number for them, so moving from the
// test sign-in to the app's own client keeps every user.
import { createPrivateKey, sign } from "node:crypto";
import { base64url, fail, isLocalPath, newSecret, nowSeconds, oidcJson, openPending, sha256 } from "./lib.mjs";

export { isLocalPath };

export const PENDING_TTL_SECONDS = 15 * 60;

const PROVIDERS = {
  google: {
    label: "Google",
    issuer: "https://accounts.google.com",
    authorize: "https://accounts.google.com/o/oauth2/v2/auth",
    token: "https://oauth2.googleapis.com/token",
    jwks: "https://www.googleapis.com/oauth2/v3/certs",
    scopes: "openid email profile",
  },
  github: {
    label: "GitHub",
    issuer: "https://github.com",
    authorize: "https://github.com/login/oauth/authorize",
    token: "https://github.com/login/oauth/access_token",
    api: "https://api.github.com",
    // A GitHub App ignores these: its permission "Email addresses: read" says it.
    scopes: "read:user user:email",
  },
  apple: {
    label: "Apple",
    issuer: "https://appleid.apple.com",
    authorize: "https://appleid.apple.com/auth/authorize",
    token: "https://appleid.apple.com/auth/token",
    jwks: "https://appleid.apple.com/auth/keys",
    // With any scope Apple comes back with a form its page posts, never with a plain address:
    // POST /auth/social/apple/callback (workflows/v1/auth/social-return) turns it into the usual GET.
    scopes: "email",
    extra: { response_mode: "form_post" },
  },
};
export const PROVIDER_NAMES = Object.keys(PROVIDERS);
export const labelOf = (name) => PROVIDERS[name]?.label ?? name;

/** The providers as a person reads them: "google, github or apple". */
const NAMES = PROVIDER_NAMES.join(", ").replace(/, (?=[^,]*$)/, " or ");
const needs = (name) => (name === "apple" ? ["clientId", "teamId", "keyId", "privateKey"] : ["clientId", "clientSecret"]);

const isUrl = (value) => /^https?:\/\/[^\s/?#]+/.test(value);
const trimmed = (value) => String(value ?? "").trim().replace(/\/+$/, "");

/** A stand-in's endpoints under `base`: a fake provider in a test, or a GitHub Enterprise Server. */
function endpointsAt(name, base) {
  if (name !== "github") return { issuer: base, authorize: `${base}/authorize`, token: `${base}/token`, jwks: `${base}/jwks` };
  return { issuer: base, authorize: `${base}/login/oauth/authorize`, token: `${base}/login/oauth/access_token`, api: `${base}/api/v3` };
}

/** The mode `name` runs in with this connection: `own` client, BLOK Cloud's `test` sign-in, or null. */
export function modeOf(ctx, name) {
  const conn = ctx?.connections?.social ?? {};
  if (needs(name).every((field) => conn[`${name}.${field}`])) return "own";
  // Apple gives no sign-in to lend: its clients name one app.
  if (name === "apple") return null;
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

/** The text of a .p8 file as Node takes it: a connection typed on one line has `\\n` for its line ends, or lost them. */
function applePem(value) {
  const body = String(value).replace(/\\n/g, "\n").replace(/-----(BEGIN|END) PRIVATE KEY-----/g, "").replace(/\s+/g, "");
  return `-----BEGIN PRIVATE KEY-----\n${body}\n-----END PRIVATE KEY-----\n`;
}

/**
 * Apple's client secret: a token the app signs with its own key (ES256), here for five minutes and one
 * sign-in, so nothing has to be renewed every six months. Dated a minute back, for clocks that differ.
 */
function appleSecret(ctx, conn, audience) {
  const now = nowSeconds(ctx);
  const part = (value) => base64url(JSON.stringify(value));
  const head = part({ alg: "ES256", kid: String(conn["apple.keyId"]).trim(), typ: "JWT" });
  const body = part({ iss: String(conn["apple.teamId"]).trim(), iat: now - 60, exp: now + 300, aud: audience, sub: String(conn["apple.clientId"]).trim() });
  let key = null;
  try {
    key = createPrivateKey(applePem(conn["apple.privateKey"]));
  } catch {
    // What is wrong with a key is never quoted.
  }
  if (key?.asymmetricKeyDetails?.namedCurve !== "prime256v1") fail("social_not_configured", "apple.privateKey is not the text of the .p8 file Apple gave.");
  return `${head}.${body}.${base64url(sign("sha256", Buffer.from(`${head}.${body}`), { key, dsaEncoding: "ieee-p1363" }))}`;
}

/** Everything a sign-in with `name` needs, checked. */
export function socialConfig(ctx, input) {
  const name = String(input.provider ?? "");
  if (!Object.hasOwn(PROVIDERS, name)) fail("unknown_provider", `Sign in with ${NAMES}.`);
  const mode = modeOf(ctx, name);
  if (!mode) fail("unknown_provider", `Sign-in with ${name} is not on in this app: give the social connection ${needs(name).map((field) => `${name}.${field}`).join(", ")}.`);
  const site = siteOf(input);
  if (!site) fail("social_not_configured", "Set BLOK_PUBLIC_URL to the address people open this app at.");
  const conn = ctx.connections.social;
  const base = trimmed(conn[`${name}.baseUrl`]);
  if (base && !isUrl(base)) fail("social_not_configured", `${name}.baseUrl is not a web address.`);
  if (name === "apple" && !base && site.startsWith("http://")) fail("social_not_configured", "Apple signs people in only on an https address, never on localhost.");
  const at = { ...PROVIDERS[name], ...(base ? endpointsAt(name, base) : {}) };
  const redirectUri = `${site}/auth/social/${name}/callback`;
  if (name === "apple") {
    const client = { clientId: String(conn["apple.clientId"]).trim(), clientSecret: appleSecret(ctx, conn, at.issuer) };
    return { name, mode, ...at, authority: at.issuer, redirectUri, ...client };
  }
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

// ---- The cookies of a sign-in under way. On https their names start with `__Host-`: a browser takes
// such a cookie only from this very host, over https, for the whole site. Plain names are for http,
// where no browser takes the others: `blokctl dev`. The two are never read in each other's place. ----

const COOKIES = { state: "blok_social_state", pending: "blok_social_pending", mfa: "blok_social_mfa" };

/** Whether this app is opened over plain http. An address it does not know counts as https. */
export const plainHttp = (input) => siteOf(input)?.startsWith("http://") === true;

/** The value of the cookie `which` in the request's Cookie header, or null: also when it comes twice. */
export function cookieOf(input, which) {
  const name = `${plainHttp(input) ? "" : "__Host-"}${COOKIES[which]}`;
  const values = [input.cookie ?? []].flat()
    .flatMap((line) => String(line).split(";"))
    .map((pair) => pair.trim())
    .filter((pair) => pair.startsWith(`${name}=`))
    .map((pair) => pair.slice(name.length + 1));
  return values.length === 1 && values[0] !== "" ? values[0] : null;
}

const MESSAGES = {
  invalid_state: "This sign-in expired. Try again.",
  invalid_pending: "This sign-in expired. Try again.",
  invalid_code: "The code is wrong or expired.",
  too_many_attempts: "Too many tries. Wait a few minutes.",
  social_refused: "The sign-in was canceled or refused. Try again.",
  social_unreachable: "The provider did not answer. Try again in a moment.",
  social_not_configured: "This app's sign-in is not set up yet.",
  unknown_provider: "This app does not sign people in that way.",
  unknown_user: "There is no account with this e-mail here.",
  code_not_sent: "The code could not be sent. Try again in a moment.",
  mail_not_set_up: "This sign-in needs a code sent by e-mail, and this app cannot send e-mail yet. Tell whoever runs it, or sign in another way.",
  too_many_requests: "Too many codes asked for. Wait a few minutes.",
};

/** An error code from an address, in words of ours; null without one. */
export function inWords(error) {
  const code = String(error ?? "");
  if (!code) return null;
  return Object.hasOwn(MESSAGES, code) ? MESSAGES[code] : "The sign-in did not work. Try again.";
}

// ---- A checked identity that waits: for the code of its e-mail, or for the second factor. ----

async function keep(ctx, token, { provider, issuer, subject, account, email, returnTo }, wait = {}) {
  const now = nowSeconds(ctx);
  await ctx.sql(
    "INSERT INTO blok_auth_social_pending (token_hash, provider, issuer, subject, account, email, email_fixed, user_id, mfa_hash, return_to, expires_at, created_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
    [sha256(token), provider, issuer, subject, account ?? null, email, email ? 1 : 0, wait.userId ?? null, wait.mfaHash ?? null, returnTo ?? null, now + PENDING_TTL_SECONDS, now],
  );
  return token;
}

/** Holds an identity until its e-mail is proved; answers the token, of which only the hash is kept. */
export const openSocialPending = (ctx, identity) => keep(ctx, newSecret("sp_"), identity);

/** Holds an identity until `userId` gives the second factor; answers that hold's token (auth/social-totp@1). */
export async function holdForSecondFactor(ctx, identity, userId) {
  const token = await openPending(ctx, userId, nowSeconds(ctx));
  await keep(ctx, newSecret("sp_"), identity, { userId, mfaHash: sha256(token) });
  return token;
}

const HELD = "SELECT token_hash, provider, issuer, subject, account, email, email_fixed, challenge_id, user_id, return_to FROM blok_auth_social_pending";
const live = (row) => row ?? fail("invalid_pending", "This sign-in expired or was finished; start again.");

/** The live sign-in of `token` that waits for a code (`invalid_pending` else). */
export async function socialPending(ctx, token) {
  const { rows } = await ctx.sql(
    `${HELD} WHERE token_hash = $1 AND mfa_hash IS NULL AND used_at IS NULL AND expires_at > $2`,
    [sha256(String(token ?? "")), nowSeconds(ctx)],
  );
  return live(rows[0]);
}

/** The live sign-in that waits for the second factor under `token` (`invalid_pending` else). */
export async function heldForSecondFactor(ctx, token) {
  const { rows } = await ctx.sql(
    `${HELD} WHERE mfa_hash = $1 AND used_at IS NULL AND expires_at > $2`,
    [sha256(String(token ?? "")), nowSeconds(ctx)],
  );
  return live(rows[0]);
}

/** Spends a held sign-in once (a guarded update: of two at the same time, one wins). */
export async function spendHeld(ctx, row) {
  const { rowsAffected } = await ctx.sql(
    "UPDATE blok_auth_social_pending SET used_at = $1 WHERE token_hash = $2 AND used_at IS NULL",
    [nowSeconds(ctx), row.token_hash],
  );
  if (rowsAffected !== 1) fail("invalid_pending", "This sign-in was already finished; start again.");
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
