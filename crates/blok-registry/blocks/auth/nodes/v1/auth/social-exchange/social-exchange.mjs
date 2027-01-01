// Official @blok/auth sign-in with Google, GitHub or Apple, step 2 (adapter: {{ADAPTER}}).
// Takes the provider's redirect back: finds the live state auth/social-start@1 kept for this very
// provider, trades the code with the PKCE verifier and spends the state (one callback wins). Google
// and Apple answer an id_token, for jwt/verify@1 to check against their keys; GitHub has none, so its profile
// and main verified e-mail are read here, and its token goes no further than this step.
import { fail, normalizeEmail, nowSeconds, sameText, sha256 } from "../lib/lib.mjs";
import { askProvider, socialConfig, stateProvider } from "../lib/social.mjs";

const FORM = { "content-type": "application/x-www-form-urlencoded", accept: "application/json" };
const asCode = (value) => String(value).replace(/[^a-z0-9_.-]/gi, "").slice(0, 60);

/** The name a person has at GitHub, to show it to them. */
const loginOf = (value) => (typeof value === "string" && /^[\w-]{1,100}$/.test(value) ? value : null);

async function trade(cfg, code, verifier) {
  const form = new URLSearchParams({
    grant_type: "authorization_code", code, redirect_uri: cfg.redirectUri, code_verifier: verifier,
    client_id: cfg.clientId, client_secret: cfg.clientSecret,
  });
  const answer = await askProvider(cfg, cfg.token, { method: "POST", headers: FORM, body: form.toString() });
  // GitHub refuses with a 200 that holds an error.
  if (answer.error) fail("social_refused", `${cfg.name} refused this sign-in (${asCode(answer.error)}).`);
  return answer;
}

/** GitHub's number and name for the person, and their main e-mail when GitHub verified it. */
async function githubProfile(cfg, token) {
  if (typeof token !== "string" || !token) fail("social_refused", "github answered no token.");
  const headers = { authorization: `Bearer ${token}`, accept: "application/vnd.github+json", "user-agent": "blok-auth" };
  const user = await askProvider(cfg, `${cfg.api}/user`, { headers });
  if (!Number.isSafeInteger(user.id) || user.id <= 0) fail("social_refused", "github did not say who this is.");
  // Without the permission to read e-mails GitHub refuses: the person then types one and proves it.
  const emails = await askProvider(cfg, `${cfg.api}/user/emails`, { headers }).catch((err) => {
    if (err?.code === "social_refused") return [];
    throw err;
  });
  const main = Array.isArray(emails) ? emails.find((e) => e?.primary === true && e?.verified === true) : null;
  const email = normalizeEmail(main?.email);
  return { sub: String(user.id), login: loginOf(user.login), email: email && !email.endsWith("@users.noreply.github.com") ? email : null, emailVerified: email !== null, hd: null };
}

/** What the test sign-in answers of a person, only when it is the answer to this very sign-in. */
function testProfile(cfg, answer, nonce) {
  if (answer.aud !== cfg.clientId || answer.provider !== cfg.name || !sameText(answer.nonce ?? "", nonce) || typeof answer.sub !== "string" || !answer.sub) {
    fail("social_refused", "The test sign-in answered for another one.");
  }
  return { sub: answer.sub, login: loginOf(answer.login), email: normalizeEmail(answer.email), emailVerified: answer.email_verified === true, hd: typeof answer.hd === "string" && answer.hd ? answer.hd : null };
}

export default async function execute(input, ctx) {
  const cfg = socialConfig(ctx, input);
  const code = String(input.code ?? "");
  const stateHash = sha256(String(input.state ?? ""));
  const now = nowSeconds(ctx);
  const row = (
    await ctx.sql(
      "SELECT issuer, code_verifier, nonce, return_to FROM blok_auth_oidc_states WHERE state_hash = $1 AND provider = $2 AND used_at IS NULL AND expires_at > $3",
      [stateHash, stateProvider(cfg), now],
    )
  ).rows[0];
  // Another authority: the app moved from the test sign-in to its own client half way.
  if (!row || row.issuer !== cfg.authority) fail("invalid_state", "This sign-in expired or was already used; start again.");
  if (input.error) fail("social_refused", `${cfg.name} answered ${asCode(input.error)}.`);
  if (!code) fail("invalid_state", "This sign-in came back without a code; start again.");
  const answer = await trade(cfg, code, row.code_verifier);
  let idToken = null;
  let jwks = null;
  let profile = null;
  if (cfg.mode === "test") profile = testProfile(cfg, answer, row.nonce);
  else if (cfg.name === "github") profile = await githubProfile(cfg, answer.access_token);
  else {
    if (typeof answer.id_token !== "string") fail("social_refused", `${cfg.name} answered no id_token.`);
    idToken = answer.id_token;
    jwks = await askProvider(cfg, cfg.jwks);
  }
  const { rowsAffected } = await ctx.sql(
    "UPDATE blok_auth_oidc_states SET used_at = $1 WHERE state_hash = $2 AND used_at IS NULL",
    [now, stateHash],
  );
  if (rowsAffected !== 1) fail("invalid_state", "This sign-in was already used; start again.");
  return { provider: cfg.name, mode: cfg.mode, issuer: cfg.issuer, clientId: cfg.clientId, nonce: row.nonce, idToken, jwks, profile, returnTo: row.return_to ?? null };
}
