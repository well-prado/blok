// Stand-ins of Google and GitHub for the sign-in tests: they check what a real one checks (client,
// secret, exact address back, single-use code, PKCE) and say who signs in from `who`.
import { createHash, generateKeyPairSync, randomUUID, sign } from "node:crypto";
import { createServer } from "node:http";

const b64 = (v) => Buffer.from(typeof v === "string" ? v : JSON.stringify(v)).toString("base64url");
const { publicKey, privateKey } = generateKeyPairSync("rsa", { modulusLength: 2048 });

export async function fakeProviders({ clientId, clientSecret, redirectUris }) {
  const who = { google: null, github: null };
  const codes = new Map();
  const seen = { trades: 0, refused: [] };
  const authorize = (kind, url) => {
    const q = url.searchParams;
    const why = q.get("client_id") !== clientId ? "client" : !redirectUris().includes(q.get("redirect_uri")) ? "redirect_uri" : q.get("code_challenge_method") !== "S256" || !q.get("code_challenge") ? "pkce" : !q.get("state") ? "state" : null;
    if (why) return seen.refused.push(why), { status: 400, body: { error: why } };
    const code = randomUUID();
    codes.set(code, { kind, challenge: q.get("code_challenge"), nonce: q.get("nonce"), redirectUri: q.get("redirect_uri"), person: who[kind] });
    const back = new URL(q.get("redirect_uri"));
    back.searchParams.set("code", code);
    back.searchParams.set("state", q.get("state"));
    return { status: 302, headers: { location: back.href } };
  };
  const trade = (kind, form) => {
    seen.trades += 1;
    const held = codes.get(form.get("code"));
    codes.delete(form.get("code"));
    const ok = held?.kind === kind && form.get("client_id") === clientId && form.get("client_secret") === clientSecret && form.get("redirect_uri") === held.redirectUri
      && createHash("sha256").update(form.get("code_verifier") ?? "").digest("base64url") === held.challenge;
    return ok ? held : null;
  };
  const server = createServer(async (req, res) => {
    const url = new URL(req.url, "http://x");
    let text = "";
    for await (const part of req) text += part;
    const form = new URLSearchParams(text);
    const base = `http://${req.headers.host}`;
    const person = () => JSON.parse(Buffer.from((req.headers.authorization ?? "").replace("Bearer ghu_", ""), "base64url").toString() || "null");
    const routes = {
      "/google/authorize": () => authorize("google", url),
      "/google/jwks": () => ({ body: { keys: [{ ...publicKey.export({ format: "jwk" }), kid: "g1", alg: "RS256", use: "sig" }] } }),
      "/google/token": () => {
        const held = trade("google", form);
        if (!held) return { status: 400, body: { error: "invalid_grant" } };
        const now = Math.floor(Date.now() / 1000);
        const claims = { iss: `${base}/google`, aud: clientId, iat: now, exp: now + 3600, nonce: held.nonce, ...held.person };
        const head = `${b64({ alg: "RS256", kid: "g1", typ: "JWT" })}.${b64(claims)}`;
        return { body: { id_token: `${head}.${sign("sha256", Buffer.from(head), privateKey).toString("base64url")}`, access_token: "ya29.never-shown" } };
      },
      "/github/login/oauth/authorize": () => authorize("github", url),
      "/github/login/oauth/access_token": () => {
        const held = trade("github", form);
        // GitHub refuses with a 200.
        return { body: held ? { access_token: `ghu_${b64(held.person)}`, token_type: "bearer" } : { error: "bad_verification_code" } };
      },
      "/github/api/v3/user": () => ({ body: { id: person().id, login: person().login } }),
      "/github/api/v3/user/emails": () => (person().emails ? { body: person().emails } : { status: 403, body: { message: "Resource not accessible by integration" } }),
    };
    const { status = 200, headers = {}, body } = routes[url.pathname]?.() ?? { status: 404, body: {} };
    res.writeHead(status, { "content-type": "application/json", ...headers });
    res.end(body ? JSON.stringify(body) : "");
  });
  await new Promise((done) => server.listen(0, "127.0.0.1", done));
  return { base: `http://127.0.0.1:${server.address().port}`, who, seen, close: () => server.close() };
}

/** Every value a browser of this test was given in a cookie. */
export const given = new Set();

/** A browser as far as sign-in goes: cookies per site, and redirects followed one at a time. */
export function browser() {
  const jar = new Map();
  const site = (url) => new URL(url).host;
  const visit = async (url, init = {}) => {
    const cookies = jar.get(site(url)) ?? new Map();
    const cookie = [...cookies].map(([k, v]) => `${k}=${v}`).join("; ");
    const res = await fetch(url, { redirect: "manual", ...init, headers: { accept: "text/html", ...(cookie ? { cookie } : {}), ...init.headers } });
    for (const line of res.headers.getSetCookie()) {
      const [pair, ...attrs] = line.split("; ");
      const [name, value] = [pair.slice(0, pair.indexOf("=")), pair.slice(pair.indexOf("=") + 1)];
      if (value.length > 16) given.add(value);
      if (attrs.includes("Max-Age=0") || value === "") cookies.delete(name);
      else cookies.set(name, value);
    }
    jar.set(site(url), cookies);
    const location = res.headers.get("location");
    return { status: res.status, location: location && new URL(location, url).href, text: await res.text(), url };
  };
  return {
    visit,
    /** Follows redirects until a page answers. */
    async open(url, init) {
      let at = await visit(url, init);
      for (let i = 0; i < 10 && at.location; i += 1) at = await visit(at.location);
      return at;
    },
    post: (url, fields, headers = {}) => visit(url, { method: "POST", headers: { "content-type": "application/x-www-form-urlencoded", origin: new URL(url).origin, ...headers }, body: new URLSearchParams(fields).toString() }),
    cookie: (url, name) => jar.get(site(url))?.get(name),
    set: (url, name, value) => jar.set(site(url), new Map([...(jar.get(site(url)) ?? []), [name, value]])),
  };
}
