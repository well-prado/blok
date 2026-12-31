// Official @blok/auth OpenID Connect provider, authorization endpoint (adapter: {{ADAPTER}}).
// Checks the client and its exact redirect URI first (an error about them is shown here, never
// sent to an unchecked URI), then answers where to send the browser: the client's redirect URI
// with a single-use 60-second code (PKCE S256 required, `plain` refused), the same URI with an
// OAuth error, or this app's sign-in page when nobody is signed in. It never makes a user: only a
// person already signed in to this app gets a code.
import { claimedJustNow, fail, isLocalPath, nowSeconds, sha256, userById } from "../lib/lib.mjs";
import { CODE_TTL_SECONDS, clientById, isPkceText, knownScopes, newCode, oauthConfig } from "../lib/oauth.mjs";

/** A path of this site to send a visitor who must sign in (/login), never another origin. */
function localPath(value) {
  const path = String(value || "/login");
  if (!isLocalPath(path)) fail("invalid_input", "loginPath must be a path of this site.");
  return path;
}

/** The authorization request as a query string, to come back to after signing in. */
function authorizeAgain(input) {
  const names = {
    response_type: input.responseType, client_id: input.clientId, redirect_uri: input.redirectUri, scope: input.scope,
    state: input.state, nonce: input.nonce, code_challenge: input.codeChallenge, code_challenge_method: input.codeChallengeMethod,
  };
  const q = new URLSearchParams();
  for (const [k, v] of Object.entries(names)) if (v != null && v !== "") q.set(k, String(v));
  return `/oauth/authorize?${q}`;
}

export default async function execute(input, ctx) {
  const cfg = oauthConfig(ctx);
  const loginPath = localPath(input.loginPath);
  const client = await clientById(ctx, input.clientId);
  if (!client) fail("invalid_client", "Unknown client_id: register the app with workflows/auth/oauth-client-add@1.");
  if (!input.redirectUri || !client.redirect_uris.includes(String(input.redirectUri))) {
    fail("invalid_redirect_uri", "redirect_uri is not one this client registered (they match exactly).");
  }
  const back = (params) => {
    const url = new URL(String(input.redirectUri));
    for (const [k, v] of Object.entries(params)) url.searchParams.set(k, v);
    if (input.state != null && input.state !== "") url.searchParams.set("state", String(input.state));
    url.searchParams.set("iss", cfg.issuer);
    return { location: url.href, outcome: params.code ? "code" : params.error };
  };
  if (input.responseType !== "code") return back({ error: "unsupported_response_type", error_description: "Only response_type=code." });
  if (!client.grant_types.includes("authorization_code")) return back({ error: "unauthorized_client", error_description: "This client may not use the authorization code." });
  if (input.codeChallengeMethod !== "S256" || !isPkceText(input.codeChallenge)) {
    return back({ error: "invalid_request", error_description: "PKCE is required: code_challenge with code_challenge_method=S256." });
  }
  const scopes = knownScopes(input.scope);
  const prompts = String(input.prompt ?? "").split(/\s+/).filter(Boolean);
  const now = nowSeconds(ctx);
  const user = input.subject ? await userById(ctx, String(input.subject)) : null;
  // A session from before the person proved the e-mail is over, though its access token still works.
  if (!user || (await claimedJustNow(ctx, user.id, now, input.sessionId))) {
    if (prompts.includes("none")) return back({ error: "login_required" });
    return { location: `${loginPath}?returnTo=${encodeURIComponent(authorizeAgain(input))}`, outcome: "login" };
  }
  const code = newCode();
  await ctx.sql(
    "INSERT INTO blok_oauth_codes (code_hash, client_id, user_id, redirect_uri, code_challenge, nonce, scope, auth_time, expires_at, created_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
    [sha256(code), client.client_id, user.id, String(input.redirectUri), String(input.codeChallenge), input.nonce ? String(input.nonce) : null, scopes.join(" "), Number(input.authTime) || now, now + CODE_TTL_SECONDS, now],
  );
  return back({ code });
}
