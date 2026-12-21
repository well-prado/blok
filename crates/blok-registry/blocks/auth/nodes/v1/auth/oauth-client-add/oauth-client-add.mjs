// Official @blok/auth OpenID Connect provider, client registration by the operator (adapter:
// {{ADAPTER}}). Adds an app that may sign this app's users in: its exact redirect URIs, the URIs
// a logout may return to, its grants, and either a secret (shown once; only its SHA-256 is kept)
// or none for a public client (a CLI, a single-page app), which must use PKCE like every client.
import { fail, newId, newSecret, nowSeconds, sha256 } from "../lib/lib.mjs";
import { GRANTS, clientById } from "../lib/oauth.mjs";

/** An absolute redirect URI: https, or http only for a loopback host (RFC 8252); no fragment. */
function checkedUri(text) {
  let url;
  try {
    url = new URL(String(text));
  } catch {
    fail("invalid_input", `Not a URL: ${String(text).slice(0, 200)}`);
  }
  const loopback = ["localhost", "127.0.0.1", "[::1]"].includes(url.hostname);
  if (url.hash || !(url.protocol === "https:" || (url.protocol === "http:" && loopback))) {
    fail("invalid_input", `A redirect URI is https (http only on localhost) and has no #fragment: ${url.href}`);
  }
  // Kept as given: a client sends its redirect_uri byte for byte, and they match exactly.
  return String(text);
}

export default async function execute(input, ctx) {
  const name = String(input.name ?? "").trim();
  if (!name) fail("invalid_input", "name is required.");
  const grants = input.grantTypes?.length ? [...new Set(input.grantTypes.map(String))] : ["authorization_code", "refresh_token"];
  if (grants.some((g) => !GRANTS.includes(g))) fail("invalid_input", `grantTypes are among: ${GRANTS.join(", ")}.`);
  const redirects = (input.redirectUris ?? []).map(checkedUri);
  if (grants.includes("authorization_code") && redirects.length === 0) fail("invalid_input", "A client with the authorization code needs a redirect URI.");
  const logouts = (input.postLogoutRedirectUris ?? []).map(checkedUri);
  const clientId = input.clientId ? String(input.clientId) : newId("cli_");
  if (!/^[A-Za-z0-9._-]{3,64}$/.test(clientId)) fail("invalid_input", "clientId is 3 to 64 letters, digits, dots, dashes or underscores.");
  if (await clientById(ctx, clientId)) fail("client_exists", `A client ${clientId} already exists.`);
  const secret = input.public === true ? null : newSecret("ocs_");
  const { rowsAffected } = await ctx.sql(
    "INSERT INTO blok_oauth_clients (client_id, name, secret_hash, auth_method, redirect_uris, post_logout_redirect_uris, grant_types, first_party, created_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) ON CONFLICT DO NOTHING",
    [clientId, name, secret ? sha256(secret) : null, secret ? "client_secret_basic" : "none", JSON.stringify(redirects), JSON.stringify(logouts), JSON.stringify(grants), input.firstParty === false ? 0 : 1, nowSeconds(ctx)],
  );
  if (rowsAffected !== 1) fail("client_exists", `A client ${clientId} already exists.`);
  return { clientId, clientSecret: secret, redirectUris: redirects, grantTypes: grants };
}
