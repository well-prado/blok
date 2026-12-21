// @blok/auth sign-in with a provider: OAuth 2.0 authorization code with PKCE (S256), and OpenID
// Connect on top when the scopes ask for `openid` (the id_token is then required and checked:
// signature by the provider's JWKS, iss, aud, azp, exp, iat and nonce). On node:crypto alone.
//
// The provider is the `oidc` connection (provider "oidc", the fields of the catalog's oidc
// connector plus `redirectUri`): `issuer` (discovered at <issuer>/.well-known/openid-configuration)
// or `preset` (google, github), `clientId`, `clientSecret` (sent in the token request body), and
// optional `authorizationEndpoint`, `tokenEndpoint`, `jwksUri`, `jwks` (the set's JSON text),
// `userinfoEndpoint`, `emailsEndpoint` (GitHub's verified e-mail list), `scopes`, `subjectClaim`,
// `name` (the provider's key in blok_auth_identities) and `trustEmail` ("false": never link by
// e-mail). Endpoints must be https (http only on localhost); a `data:` URL is a fixed answer, for
// tests. Discovery documents and key sets are cached in the worker for 5 minutes.
import { createHash, createPublicKey, verify } from "node:crypto";
import { fail, sameText, sha256 } from "./lib.mjs";

export const FLOW_TTL_SECONDS = 600;
const CACHE_MS = 5 * 60 * 1000;
const FETCH_TIMEOUT_MS = 10_000;
const CLOCK_SKEW_SECONDS = 60;

const PRESETS = {
  google: { issuer: "https://accounts.google.com" },
  github: {
    authorizationEndpoint: "https://github.com/login/oauth/authorize",
    tokenEndpoint: "https://github.com/login/oauth/access_token",
    userinfoEndpoint: "https://api.github.com/user",
    emailsEndpoint: "https://api.github.com/user/emails",
    scopes: "read:user user:email",
    subjectClaim: "id",
  },
};

const b64url = (bytes) => Buffer.from(bytes).toString("base64url");
const derive = (label, flowToken, state) => b64url(createHash("sha256").update(`blok-${label}\n${flowToken}\n${state}`).digest());

/** The PKCE verifier and nonce of a sign-in: derived from its browser's flow token and its state, never stored. */
export const pkceVerifier = (flowToken, state) => derive("pkce", flowToken, state);
export const oidcNonce = (flowToken, state) => derive("nonce", flowToken, state);
export const pkceChallenge = (verifier) => b64url(createHash("sha256").update(verifier).digest());

/** Whether `url` may be called: https, http on this machine only, or a data: URL (a fixed answer). */
export function allowedUrl(url) {
  let parsed;
  try {
    parsed = new URL(String(url));
  } catch {
    return false;
  }
  if (parsed.protocol === "https:" || parsed.protocol === "data:") return true;
  return parsed.protocol === "http:" && ["localhost", "127.0.0.1", "[::1]"].includes(parsed.hostname);
}

/** The provider settings of the `oidc` connection, preset applied; not_configured when unusable. */
export function providerConfig(connection) {
  const fields = connection ?? {};
  const preset = fields.preset ? PRESETS[String(fields.preset).toLowerCase()] : {};
  if (!preset) fail("not_configured", `Unknown oidc preset "${fields.preset}" (google, github).`);
  const pick = (key) => {
    const value = fields[key] ?? preset[key];
    return value == null || String(value).trim() === "" ? null : String(value).trim();
  };
  const cfg = {
    issuer: pick("issuer")?.replace(/\/+$/, "") ?? null,
    clientId: pick("clientId"),
    clientSecret: pick("clientSecret"),
    redirectUri: pick("redirectUri"),
    scopes: pick("scopes") ?? "openid email profile",
    authorizationEndpoint: pick("authorizationEndpoint"),
    tokenEndpoint: pick("tokenEndpoint"),
    jwksUri: pick("jwksUri"),
    jwks: pick("jwks"),
    userinfoEndpoint: pick("userinfoEndpoint"),
    emailsEndpoint: pick("emailsEndpoint"),
    subjectClaim: pick("subjectClaim") ?? "sub",
    trustEmail: pick("trustEmail") !== "false",
  };
  cfg.oidc = cfg.scopes.split(/\s+/).includes("openid");
  cfg.name = pick("name") ?? (fields.preset ? String(fields.preset).toLowerCase() : cfg.issuer ? new URL(cfg.issuer).host : null);
  if (!cfg.clientId || !cfg.redirectUri || !cfg.name) fail("not_configured", "The oidc connection needs clientId, redirectUri and issuer, preset or name.");
  if (cfg.oidc && !cfg.issuer) fail("not_configured", "An OpenID Connect provider needs its issuer.");
  if (!cfg.issuer && !(cfg.authorizationEndpoint && cfg.tokenEndpoint)) fail("not_configured", "Give the issuer, or authorizationEndpoint and tokenEndpoint.");
  for (const key of ["issuer", "redirectUri", "authorizationEndpoint", "tokenEndpoint", "jwksUri", "userinfoEndpoint", "emailsEndpoint"]) {
    if (cfg[key] && !allowedUrl(cfg[key])) fail("not_configured", `${key} must be an https URL.`);
  }
  return cfg;
}

const cache = new Map();

async function fetchJson(url, init = {}) {
  if (!allowedUrl(url)) fail("provider_unavailable", "The provider gave an endpoint that is not https.");
  let response;
  try {
    response = await fetch(url, { ...init, redirect: "error", signal: AbortSignal.timeout(FETCH_TIMEOUT_MS) });
  } catch {
    fail("provider_unavailable", "The sign-in provider could not be reached.");
  }
  const text = await response.text().catch(() => "");
  let body = null;
  try {
    body = JSON.parse(text);
  } catch {
    body = null;
  }
  if (response.status >= 500 || response.status === 429) fail("provider_unavailable", `The sign-in provider answered ${response.status}.`);
  if (response.status >= 400 || body?.error) fail("provider_refused", `The sign-in provider refused: ${body?.error ?? response.status}.`);
  if (!body || typeof body !== "object") fail("provider_refused", "The sign-in provider answered something that is not JSON.");
  return body;
}

async function cachedJson(url, fresh = false) {
  const hit = cache.get(url);
  if (!fresh && hit && hit.until > Date.now()) return hit.value;
  const value = await fetchJson(url, { headers: { accept: "application/json" } });
  cache.set(url, { value, until: Date.now() + CACHE_MS });
  return value;
}

/** The provider's endpoints: the connection's, else its discovery document's (whose issuer must match). */
export async function endpoints(cfg) {
  const missing = !cfg.authorizationEndpoint || !cfg.tokenEndpoint || (cfg.oidc && !cfg.jwksUri && !cfg.jwks);
  if (!missing || !cfg.issuer) return cfg;
  const doc = await cachedJson(`${cfg.issuer}/.well-known/openid-configuration`);
  if (String(doc.issuer ?? "").replace(/\/+$/, "") !== cfg.issuer) fail("provider_refused", "The discovery document names another issuer.");
  return {
    ...cfg,
    authorizationEndpoint: cfg.authorizationEndpoint ?? doc.authorization_endpoint ?? null,
    tokenEndpoint: cfg.tokenEndpoint ?? doc.token_endpoint ?? null,
    jwksUri: cfg.jwksUri ?? doc.jwks_uri ?? null,
    userinfoEndpoint: cfg.userinfoEndpoint ?? doc.userinfo_endpoint ?? null,
  };
}

/** The authorization URL of a sign-in (code flow, PKCE S256, state, nonce when OpenID Connect). */
export function authorizeUrl(cfg, state, verifier, nonce, prompt) {
  if (!cfg.authorizationEndpoint || !allowedUrl(cfg.authorizationEndpoint)) fail("provider_refused", "The provider has no usable authorization endpoint.");
  const url = new URL(cfg.authorizationEndpoint);
  const params = {
    response_type: "code",
    client_id: cfg.clientId,
    redirect_uri: cfg.redirectUri,
    scope: cfg.scopes,
    state,
    code_challenge: pkceChallenge(verifier),
    code_challenge_method: "S256",
  };
  if (cfg.oidc) params.nonce = nonce;
  if (prompt) params.prompt = prompt;
  for (const [key, value] of Object.entries(params)) url.searchParams.set(key, value);
  return url.toString();
}

/** Trades the code for the provider's tokens (client_secret_post, PKCE verifier). */
export async function exchangeCode(cfg, code, verifier) {
  if (!cfg.tokenEndpoint) fail("provider_refused", "The provider has no token endpoint.");
  const form = new URLSearchParams({ grant_type: "authorization_code", code, redirect_uri: cfg.redirectUri, client_id: cfg.clientId, code_verifier: verifier });
  if (cfg.clientSecret) form.set("client_secret", cfg.clientSecret);
  return fetchJson(cfg.tokenEndpoint, {
    method: "POST",
    headers: { "content-type": "application/x-www-form-urlencoded", accept: "application/json" },
    body: form.toString(),
  });
}

function decodeJwt(token) {
  const parts = String(token ?? "").split(".");
  if (parts.length !== 3) return null;
  try {
    return {
      header: JSON.parse(Buffer.from(parts[0], "base64url").toString("utf8")),
      claims: JSON.parse(Buffer.from(parts[1], "base64url").toString("utf8")),
      input: Buffer.from(`${parts[0]}.${parts[1]}`),
      signature: Buffer.from(parts[2], "base64url"),
    };
  } catch {
    return null;
  }
}

const KEY_TYPES = { RS256: { kty: "RSA" }, ES256: { kty: "EC", crv: "P-256" } };

function signatureHolds(jwt, jwk) {
  const want = KEY_TYPES[jwt.header.alg];
  if (!want || jwk?.kty !== want.kty || (want.crv && jwk.crv !== want.crv) || (jwk.alg && jwk.alg !== jwt.header.alg)) return false;
  if (jwk.use && jwk.use !== "sig") return false;
  try {
    const key = createPublicKey({ key: jwk, format: "jwk" });
    return jwt.header.alg === "ES256"
      ? verify("sha256", jwt.input, { key, dsaEncoding: "ieee-p1363" }, jwt.signature)
      : verify("sha256", jwt.input, key, jwt.signature);
  } catch {
    return false;
  }
}

function candidates(set, jwt) {
  const keys = Array.isArray(set?.keys) ? set.keys : set?.kty ? [set] : [];
  const kid = jwt.header.kid;
  return kid == null ? keys : keys.filter((k) => k.kid === kid);
}

async function keySet(cfg, fresh) {
  if (cfg.jwks) {
    try {
      return JSON.parse(cfg.jwks);
    } catch {
      fail("not_configured", "The oidc connection's jwks is not JSON.");
    }
  }
  if (!cfg.jwksUri) fail("provider_refused", "The provider publishes no keys (jwks_uri).");
  return cachedJson(cfg.jwksUri, fresh);
}

/** Checks an id_token (RS256 or ES256 only) and answers its claims; invalid_id_token otherwise. */
export async function verifyIdToken(cfg, idToken, nonce, now) {
  const bad = (why) => fail("invalid_id_token", `The provider's id_token ${why}.`);
  const jwt = decodeJwt(idToken);
  if (!jwt) bad("is malformed");
  if (!KEY_TYPES[jwt.header.alg]) bad(`uses ${jwt.header.alg}, not RS256 or ES256`);
  let keys = candidates(await keySet(cfg, false), jwt);
  if (keys.length === 0 && !cfg.jwks) keys = candidates(await keySet(cfg, true), jwt); // a rotated key
  if (!keys.some((jwk) => signatureHolds(jwt, jwk))) bad("signature does not verify");
  const c = jwt.claims;
  if (c.iss !== cfg.issuer && String(c.iss ?? "").replace(/\/+$/, "") !== cfg.issuer) bad("was issued by another issuer");
  const audiences = Array.isArray(c.aud) ? c.aud : [c.aud];
  if (!audiences.includes(cfg.clientId)) bad("is for another client");
  if ((audiences.length > 1 || c.azp != null) && c.azp !== cfg.clientId) bad("was given to another party (azp)");
  if (typeof c.exp !== "number" || c.exp + CLOCK_SKEW_SECONDS < now) bad("expired");
  if (typeof c.iat === "number" && c.iat - CLOCK_SKEW_SECONDS > now) bad("was issued in the future");
  if (typeof c.nonce !== "string" || !sameText(sha256(c.nonce), sha256(nonce))) bad("is not for this sign-in (nonce)");
  if (typeof c.sub !== "string" || c.sub === "") bad("names no subject");
  return c;
}

const truthy = (value) => value === true || value === "true";

/** GitHub-style list of the account's e-mails: the primary verified one, if any. */
async function verifiedEmail(cfg, accessToken) {
  const list = await fetchJson(cfg.emailsEndpoint, { headers: { authorization: `Bearer ${accessToken}`, accept: "application/json" } });
  const entries = Array.isArray(list) ? list : [];
  const primary = entries.find((e) => e?.primary && truthy(e?.verified) && typeof e.email === "string");
  return primary ? primary.email : null;
}

/**
 * Who signed in: the id_token's claims (OpenID Connect), completed or replaced by the userinfo
 * endpoint (whose sub must match the id_token's). The e-mail counts as verified only when the
 * provider says so and the connection trusts it.
 */
export async function identity(cfg, tokens, nonce, now) {
  const accessToken = typeof tokens.access_token === "string" ? tokens.access_token : null;
  let claims = {};
  if (cfg.oidc) {
    if (typeof tokens.id_token !== "string") fail("invalid_id_token", "The provider answered no id_token.");
    claims = await verifyIdToken(cfg, tokens.id_token, nonce, now);
  }
  const needInfo = !cfg.oidc || (claims.email == null && cfg.userinfoEndpoint);
  if (needInfo && cfg.userinfoEndpoint && accessToken) {
    const info = await fetchJson(cfg.userinfoEndpoint, { headers: { authorization: `Bearer ${accessToken}`, accept: "application/json" } });
    if (cfg.oidc && info.sub !== claims.sub) fail("invalid_id_token", "The userinfo answer is for another subject.");
    claims = { ...info, ...claims };
  }
  const subject = claims[cfg.subjectClaim];
  if (subject == null || String(subject) === "") fail("provider_refused", "The provider did not say who signed in.");
  let email = typeof claims.email === "string" ? claims.email.trim().toLowerCase() : null;
  let verified = email != null && truthy(claims.email_verified);
  if (cfg.emailsEndpoint && accessToken && !verified) {
    const listed = await verifiedEmail(cfg, accessToken);
    if (listed) {
      email = listed.trim().toLowerCase();
      verified = true;
    }
  }
  return {
    provider: cfg.name,
    subject: String(subject),
    email,
    emailVerified: verified && cfg.trustEmail,
    name: typeof claims.name === "string" ? claims.name : typeof claims.login === "string" ? claims.login : null,
  };
}
