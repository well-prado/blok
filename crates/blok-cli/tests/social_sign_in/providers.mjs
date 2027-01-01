// Stand-ins of Google, GitHub and Apple for the sign-in tests: they check what a real one checks (client,
// secret, exact address back, single-use code, PKCE) and say who signs in from `who`.
import { createHash, generateKeyPairSync, randomUUID, sign, verify } from "node:crypto";
import { createServer } from "node:http";

const b64 = (v) => Buffer.from(typeof v === "string" ? v : JSON.stringify(v)).toString("base64url");
const { publicKey, privateKey } = generateKeyPairSync("rsa", { modulusLength: 2048 });

/** The key a person downloads from Apple once (a .p8 file), and the names that go with it. */
const appleKey = generateKeyPairSync("ec", { namedCurve: "P-256" });
export const apple = { clientId: "com.shop.web", teamId: "TEAM000001", keyId: "KEY0000001", privateKey: appleKey.privateKey.export({ type: "pkcs8", format: "pem" }) };

/** Whether Apple would take this client secret: signed with that key, for Apple, for half a year at most. */
function appleSecretOk(secret, audience) {
  const [head, body, signature] = String(secret).split(".");
  const read = (part) => JSON.parse(Buffer.from(part ?? "", "base64url").toString() || "{}");
  const [h, c, now] = [read(head), read(body), Date.now() / 1000];
  return h.alg === "ES256" && h.kid === apple.keyId && c.iss === apple.teamId && c.sub === apple.clientId && c.aud === audience && c.iat <= now && c.exp > now && c.exp < now + 15777000
    && verify("sha256", Buffer.from(`${head}.${body}`), { key: appleKey.publicKey, dsaEncoding: "ieee-p1363" }, Buffer.from(signature, "base64url"));
}

export async function fakeProviders({ clientId, clientSecret, redirectUris }) {
  const who = { google: null, github: null, apple: null };
  const codes = new Map();
  const seen = { trades: 0, refused: [] };
  const authorize = (kind, url) => {
    const q = url.searchParams;
    const why = q.get("client_id") !== (kind === "apple" ? apple.clientId : clientId) ? "client" : !redirectUris().includes(q.get("redirect_uri")) ? "redirect_uri" : q.get("code_challenge_method") !== "S256" || !q.get("code_challenge") ? "pkce" : !q.get("state") ? "state" : kind === "apple" && q.get("response_mode") !== "form_post" ? "response_mode" : null;
    if (why) return seen.refused.push(why), { status: 400, body: { error: why } };
    const code = randomUUID();
    codes.set(code, { kind, challenge: q.get("code_challenge"), nonce: q.get("nonce"), redirectUri: q.get("redirect_uri"), person: who[kind] });
    // Apple answers a page that posts a form to the app: another site's request, with none of its cookies.
    if (kind === "apple") return { html: appleForm(q.get("redirect_uri"), { state: q.get("state"), code, user: JSON.stringify({ name: { firstName: "Eva" }, email: who.apple.email }) }) };
    const back = new URL(q.get("redirect_uri"));
    back.searchParams.set("code", code);
    back.searchParams.set("state", q.get("state"));
    return { status: 302, headers: { location: back.href } };
  };
  const trade = (kind, form, audience) => {
    seen.trades += 1;
    const held = codes.get(form.get("code"));
    codes.delete(form.get("code"));
    const ok = held?.kind === kind && (kind === "apple" ? form.get("client_id") === apple.clientId && appleSecretOk(form.get("client_secret"), audience) : form.get("client_id") === clientId && form.get("client_secret") === clientSecret) && form.get("redirect_uri") === held.redirectUri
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
    const token = (kind, aud) => {
      const held = trade(kind, form, `${base}/${kind}`);
      if (!held) return { status: 400, body: { error: "invalid_grant" } };
      const now = Math.floor(Date.now() / 1000);
      const claims = { iss: `${base}/${kind}`, aud, iat: now, exp: now + 3600, nonce: held.nonce, ...held.person };
      const head = `${b64({ alg: "RS256", kid: "g1", typ: "JWT" })}.${b64(claims)}`;
      return { body: { id_token: `${head}.${sign("sha256", Buffer.from(head), privateKey).toString("base64url")}`, access_token: "ya29.never-shown" } };
    };
    const routes = {
      "/google/authorize": () => authorize("google", url),
      "/google/jwks": () => ({ body: { keys: [{ ...publicKey.export({ format: "jwk" }), kid: "g1", alg: "RS256", use: "sig" }] } }),
      "/google/token": () => token("google", clientId),
      "/apple/authorize": () => authorize("apple", url),
      "/apple/jwks": () => routes["/google/jwks"](),
      "/apple/token": () => token("apple", apple.clientId),
      "/github/login/oauth/authorize": () => authorize("github", url),
      "/github/login/oauth/access_token": () => {
        const held = trade("github", form);
        // GitHub refuses with a 200.
        return { body: held ? { access_token: `ghu_${b64(held.person)}`, token_type: "bearer" } : { error: "bad_verification_code" } };
      },
      "/github/api/v3/user": () => ({ body: { id: person().id, login: person().login } }),
      "/github/api/v3/user/emails": () => (person().emails ? { body: person().emails } : { status: 403, body: { message: "Resource not accessible by integration" } }),
    };
    const { status = 200, headers = {}, body, html } = routes[url.pathname]?.() ?? { status: 404, body: {} };
    res.writeHead(status, { "content-type": html ? "text/html" : "application/json", ...headers });
    res.end(html ?? (body ? JSON.stringify(body) : ""));
  });
  await new Promise((done) => server.listen(0, "127.0.0.1", done));
  return { base: `http://127.0.0.1:${server.address().port}`, who, seen, close: () => server.close() };
}

const appleForm = (action, fields) => `<!doctype html><title>Apple</title><form method="post" action="${action}">${Object.entries(fields)
  .map(([name, value]) => `<input type="hidden" name="${name}" value="${value.replaceAll('"', "&quot;")}">`).join("")}</form><script>document.forms[0].submit()</script>`;

/** The form of Apple's page, as its browser sends it: from Apple's site. */
export function formOf(page) {
  const fields = Object.fromEntries([...page.text.matchAll(/name="(\w+)" value="([^"]*)"/g)].map(([, name, value]) => [name, value.replaceAll("&quot;", '"')]));
  return { action: /action="([^"]+)"/.exec(page.text)[1], fields, headers: { origin: new URL(page.url).origin, "sec-fetch-site": "cross-site" } };
}

/** Every value a browser of this test was given in a cookie. */
export const given = new Set();

let browsers = 0;

/** A browser as far as sign-in goes: cookies per site, and redirects followed one at a time. */
export function browser() {
  const jar = new Map();
  // Each at an address of its own, as people are: the routes count their calls by it.
  const address = `203.0.113.${(browsers += 1) % 250}`;
  const site = (url) => new URL(url).host;
  const visit = async (url, init = {}) => {
    const cookies = jar.get(site(url)) ?? new Map();
    const cookie = [...cookies].map(([k, v]) => `${k}=${v}`).join("; ");
    const res = await fetch(url, { redirect: "manual", ...init, headers: { accept: "text/html", "x-forwarded-for": address, ...(cookie ? { cookie } : {}), ...init.headers } });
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
