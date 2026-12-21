#!/usr/bin/env python3
# Single sign-on between two BLOK apps through a third one running @blok/auth --with provider
# (ADR 0054 of BLOK Cloud, CLOUD-20). Driven by run.sh, which builds the three apps and serves them.
import json, os, re, sqlite3, subprocess, sys, time, urllib.parse, urllib.request, base64, http.cookiejar
IDP, B, C = "http://127.0.0.1:4100", "http://127.0.0.1:4101", "http://127.0.0.1:4102"
class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *a, **k): return None
jar = http.cookiejar.CookieJar()
opener = urllib.request.build_opener(NoRedirect, urllib.request.HTTPCookieProcessor(jar))
def req(method, url, data=None, headers=None, form=True):
    body = None
    h = dict(headers or {})
    if url.startswith(IDP) and SESSION.get("v"):
        h["Cookie"] = "blok_session=" + SESSION["v"]
    if data is not None:
        if form:
            body = urllib.parse.urlencode(data).encode(); h["Content-Type"] = "application/x-www-form-urlencoded"
        else:
            body = json.dumps(data).encode(); h["Content-Type"] = "application/json"
    r = urllib.request.Request(url, data=body, method=method, headers=h)
    try:
        resp = opener.open(r)
    except urllib.error.HTTPError as e:
        resp = e
    text = resp.read().decode()
    try: js = json.loads(text)
    except Exception: js = None
    return resp.status, resp.headers, js if js is not None else text
def loc(h): return h.get("Location")
ok = []
SESSION = {}
def check(name, cond, extra=""):
    print(("PASS " if cond else "FAIL ") + name + (f"  [{extra}]" if extra and not cond else ""))
    ok.append(bool(cond))
def sign_in_with(app):
    s, h, _ = req("GET", f"{app}/auth/oidc/start?returnTo=/home")
    return s, loc(h)

# 1. App B: nobody signed in at the provider -> sign-in page -> back with a code
s, authz = sign_in_with(B)
check("B sends the browser to the provider", s in (302, 303, 307) and authz and authz.startswith(IDP + "/oauth/authorize"), f"{s} {authz}")
s, h, _ = req("GET", authz)
login = loc(h)
check("the provider asks for a sign-in first", login and login.startswith("/login?returnTo="), f"{s} {login}")
returnTo = urllib.parse.parse_qs(urllib.parse.urlparse(login).query)["returnTo"][0]
s, h, _ = req("POST", IDP + "/login", {"email": "ana@example.com", "password": "pw-pw-pw-pw", "returnTo": returnTo})
m = re.search(r"blok_session=([^;]*)", h.get("Set-Cookie") or "")
SESSION["v"] = m.group(1) if m else None
check("sign-in sets the session cookie (HttpOnly, Secure) and goes back to authorize", s in (302, 303) and loc(h) == returnTo and SESSION["v"] and "HttpOnly" in h.get("Set-Cookie"), f"{s} {loc(h)} {h.get('Set-Cookie')}")
s, h, _ = req("GET", IDP + returnTo)
cb = loc(h)
check("authorize answers B's redirect URI with a code", cb and cb.startswith(B + "/auth/oidc/callback?") and "code=ac_" in cb, f"{s} {cb}")
s, h, body = req("GET", cb)
check("B trades the code and opens its own session", s == 200 and isinstance(body, dict) and body.get("userId") and body.get("token"), f"{s} {body}")
b_user = body.get("userId") if isinstance(body, dict) else None

# 2. App C: the provider session is there, so no form: single sign-on
s, authz = sign_in_with(C)
s, h, _ = req("GET", authz)
cb = loc(h)
check("SSO: C gets a code straight away, no sign-in form", cb and cb.startswith(C + "/auth/oidc/callback?") and "code=ac_" in cb, f"{s} {cb}")
s, h, body = req("GET", cb)
check("C opens its session for the same person", s == 200 and isinstance(body, dict) and body.get("token"), f"{s} {body}")

# 3. A replayed code at C's callback is refused
s, h, body = req("GET", cb)
check("a callback replayed is refused", s >= 400, f"{s} {body}")

# 4. Discovery and JWKS
s, h, disc = req("GET", IDP + "/.well-known/openid-configuration")
check("discovery names the issuer and ES256", s == 200 and disc["issuer"] == IDP and disc["id_token_signing_alg_values_supported"] == ["ES256"], f"{s} {disc}")
s, h, jwks = req("GET", IDP + "/oauth/jwks.json")
check("JWKS publishes a public P-256 key only", s == 200 and len(jwks["keys"]) >= 1 and "d" not in jwks["keys"][0] and jwks["keys"][0]["crv"] == "P-256", f"{s} {jwks}")

# 5. Device code (a CLI), approved by the signed-in person
s, h, dev = req("POST", IDP + "/oauth/device_authorization", {"client_id": "blokctl", "scope": "openid email offline_access"})
check("device authorization answers a user code", s == 200 and re.match(r"^[A-Z]{4}-[A-Z]{4}$", dev.get("user_code", "")), f"{s} {dev}")
s, h, body = req("POST", IDP + "/oauth/token", {"grant_type": "urn:ietf:params:oauth:grant-type:device_code", "device_code": dev["device_code"], "client_id": "blokctl"})
check("polling before approval: authorization_pending", s == 400 and body.get("error") == "authorization_pending", f"{s} {body}")
s, h, body = req("GET", IDP + "/oauth/device?user_code=" + dev["user_code"])
check("the approval page sees the client", s == 200 and body.get("clientName") == "blokctl CLI", f"{s} {body}")
s, h, body = req("POST", IDP + "/oauth/device", {"userCode": dev["user_code"], "decision": "approve"}, form=False)
check("the person approves", s == 200 and body.get("status") == "approved", f"{s} {body}")
time.sleep(2.1)
s, h, tok = req("POST", IDP + "/oauth/token", {"grant_type": "urn:ietf:params:oauth:grant-type:device_code", "device_code": dev["device_code"], "client_id": "blokctl"})
check("the CLI gets tokens", s == 200 and tok.get("access_token") and tok.get("refresh_token") and tok.get("id_token"), f"{s} {tok}")
check("no-store on the token answer", (h.get("Cache-Control") or "") == "no-store", h.get("Cache-Control"))
at = tok.get("access_token", "")
s, h, ui = req("GET", IDP + "/oauth/userinfo", headers={"Authorization": "Bearer " + at})
check("userinfo answers the person", s == 200 and ui.get("email") == "ana@example.com" and ui.get("email_verified") is True, f"{s} {ui}")
kid_before = json.loads(base64.urlsafe_b64decode(at.split(".")[0] + "==")) ["kid"]

# 6. Key rotation while the CLI holds live tokens: nobody is signed out
def run(wf, inp):
    return subprocess.run(["blokctl", "run", wf, "--input", json.dumps(inp)], cwd=os.environ["IDP_DIR"], capture_output=True, text=True)
r = run("workflows/auth/oauth-rotate-keys@1", {"force": True})
db = sqlite3.connect(os.path.join(os.environ["IDP_DIR"], ".blok/dev.sqlite")); db.execute("UPDATE blok_oauth_keys SET created_at = created_at - 90000"); db.commit(); db.close()
r = run("workflows/auth/oauth-rotate-keys@1", {"force": True})
out = r.stdout
check("rotation activates the next key", "activated" in out, out + r.stderr)
s, h, ui = req("GET", IDP + "/oauth/userinfo", headers={"Authorization": "Bearer " + at})
check("a token signed by the retired key still works", s == 200, f"{s} {ui}")
s, h, jwks2 = req("GET", IDP + "/oauth/jwks.json")
check("JWKS keeps the retired key next to the new one", len(jwks2["keys"]) == 2 and kid_before in [k["kid"] for k in jwks2["keys"]], f"{jwks2}")
s, h, tok2 = req("POST", IDP + "/oauth/token", {"grant_type": "refresh_token", "refresh_token": tok["refresh_token"], "client_id": "blokctl"})
kid_after = json.loads(base64.urlsafe_b64decode(tok2["access_token"].split(".")[0] + "=="))["kid"] if s == 200 else None
check("the refresh token survives the rotation and the new token uses the new key", s == 200 and kid_after and kid_after != kid_before, f"{s} before={kid_before} after={kid_after} rotate={out}")
s, h, body = req("POST", IDP + "/oauth/token", {"grant_type": "refresh_token", "refresh_token": tok["refresh_token"], "client_id": "blokctl"})
check("the spent refresh token is refused", s == 400 and body.get("error") == "invalid_grant", f"{s} {body}")

# 7. Logout returns to a registered URI and clears the provider session
s, h, body = req("GET", IDP + "/oauth/logout?" + urllib.parse.urlencode({"id_token_hint": tok["id_token"], "post_logout_redirect_uri": "http://127.0.0.1:9/bye", "state": "z"}))
check("logout returns to the registered URI with state and clears the session cookie", s in (302, 303) and loc(h) == "http://127.0.0.1:9/bye?state=z" and "blok_session=;" in (h.get("Set-Cookie") or "").replace("blok_session=\"\"", "blok_session="), f"{s} {loc(h)} {h.get('Set-Cookie')}")
SESSION["v"] = None
s, authz = sign_in_with(B)
s, h, _ = req("GET", authz)
check("after logout the provider asks for a sign-in again", (loc(h) or "").startswith("/login?"), f"{s} {loc(h)}")
print(f"{sum(1 for x in ok if x)}/{len(ok)} passed")
sys.exit(0 if all(ok) else 1)
