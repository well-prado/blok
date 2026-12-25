//! The Inertia v3 protocol (<https://inertiajs.com/docs/v3/core-concepts/the-protocol>), ported
//! from BLOK 2's `@blokjs/inertia`. A route with `"response": { "page": "Orders/Show" }` answers
//! a first visit with the HTML shell, the page object in a JSON `<script>`, and an Inertia visit
//! (`X-Inertia: true`) with the page object alone; both vary on `X-Inertia`. A GET from a client
//! built on other assets gets 409 and reloads. A partial reload of the same component narrows the
//! props with `X-Inertia-Partial-Data` and `X-Inertia-Partial-Except`; `errors` always ships.
//!
//! `"props"` next to `"page"` (`blok_domain::PageProps`) holds deferred, optional and once props
//! back, and labels merge, prepend, deep-merge, match-on and scroll props, as the protocol names
//! them; a step reads `${request.wants.<prop>}` to compute a held-back prop only when it ships.
//!
//! A page app keeps `"flash"` messages and a failed form's errors for the next page in a signed
//! cookie, merges `"share"` props under every page's result, renders its failed pages with
//! blok.json `inertia.errorPage`, and refuses a write another site's page sent.
//!
//! With a [`PageRenderer`] (the client's SSR server), a first visit ships the page rendered on
//! the server: its `<head>` tags at [`HEAD_MARKER`] and its markup in place of the empty root.
//! A renderer that fails leaves the page to the browser, as if there were none.
//!
//! shortcut: `encryptHistory`, `clearHistory`, expiring once props and trusted cross-origin
//! callers are left out until an app asks; an `Idempotency-Key` route's page is not rendered on
//! the server.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use blok_domain::{BlokError, PageProps};
use blok_engine::Logger;
use ring::hmac;
use serde_json::{Map, Value, json};

use crate::handler::{HttpAnswer, HttpRequest};

/// Where the shell takes the page's `<head>` tags (SSR, later).
pub const HEAD_MARKER: &str = "<!--blok:head-->";
/// Where the shell takes the client bundle's `<script>` and `<link>` tags.
pub const ASSETS_MARKER: &str = "<!--blok:assets-->";
/// Where the shell takes the app root and the page object.
pub const APP_MARKER: &str = "<!--blok:app-->";

/// Where the host serves [`PAGE_ERRORS_JS`]. Under `/.well-known/blok/`: a platform's edge refuses
/// `/__blok/` from the internet.
pub const PAGE_ERRORS_PATH: &str = "/.well-known/blok/page-errors.js";
/// The script every page loads before the app's bundle (BLOK-254): what a visitor sees when a
/// visit is not answered with a page, instead of Inertia's window with the raw answer.
pub const PAGE_ERRORS_JS: &str = include_str!("page_errors.js");

/// The shell when the project has no `templates/app.html`.
pub const DEFAULT_SHELL: &str = "<!DOCTYPE html>
<html lang=\"en\">
<head>
<meta charset=\"utf-8\" />
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\" />
<title data-inertia></title>
<!--blok:head-->
<!--blok:assets-->
</head>
<body>
<!--blok:app-->
</body>
</html>
";

/// What the client's Vite plugin leaves in the build directory: how to load the bundle, and the
/// build's version (`dev` while the dev server runs).
const DESCRIPTOR_FILE: &str = ".blok-vite.json";
const VERSION_FILE: &str = ".blok-asset-version";

/// What a page's SSR rendered: the tags for its `<head>` and the app's markup.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct Rendered {
    pub head: Vec<String>,
    pub body: String,
}

/// Renders a first visit's page object on the server, as Inertia's SSR server does (`POST` the
/// page, `{ head, body }` back). `Ok(None)`: no SSR for this app now; `Err`: it failed, and the
/// browser renders the page.
#[async_trait]
pub trait PageRenderer: Send + Sync + std::fmt::Debug {
    async fn render(&self, page: &Value) -> Result<Option<Rendered>, String>;
}

/// The cookie that carries flash messages and a failed form's errors to the next page.
const FLASH_COOKIE: &str = "blok_flash";
const FLASH_ATTRS: &str = "Path=/; HttpOnly; Secure; SameSite=Lax";

/// The app's Inertia setup: its HTML shell, where its client build lives, the component of its
/// error page and the key its flash cookie is signed with.
#[derive(Debug, Clone)]
pub struct Inertia {
    shell: String,
    assets_dir: Option<PathBuf>,
    error_page: Option<String>,
    key: Option<hmac::Key>,
    ssr: Option<Arc<dyn PageRenderer>>,
    login: Option<String>,
    share: std::collections::BTreeMap<String, String>,
    env: Value,
    encrypt_history: bool,
}

impl Default for Inertia {
    fn default() -> Self {
        Self {
            shell: DEFAULT_SHELL.to_owned(),
            assets_dir: None,
            error_page: None,
            key: process_key(),
            ssr: None,
            login: None,
            share: std::collections::BTreeMap::new(),
            env: Value::Object(Map::new()),
            encrypt_history: false,
        }
    }
}

/// A key for this process alone, when the app gives none (a flash set on one replica is not
/// read on another); `None` if the OS has no randomness to give, and then no flash is kept.
fn process_key() -> Option<hmac::Key> {
    use ring::rand::SecureRandom as _;
    let mut bytes = [0u8; 32];
    ring::rand::SystemRandom::new().fill(&mut bytes).ok()?;
    Some(hmac::Key::new(hmac::HMAC_SHA256, &bytes))
}

impl Inertia {
    /// `shell` (the project's `templates/app.html`, or the default) must hold [`APP_MARKER`].
    pub fn new(shell: Option<String>, assets_dir: Option<PathBuf>) -> Result<Self, String> {
        let shell = shell.unwrap_or_else(|| DEFAULT_SHELL.to_owned());
        if !shell.contains(APP_MARKER) {
            return Err(format!(
                "templates/app.html has no {APP_MARKER}, so the app has nowhere to mount. Put it in the <body>."
            ));
        }
        Ok(Self {
            shell,
            assets_dir,
            ..Self::default()
        })
    }

    /// The component a failed page renders with `{ status, error, message }` as its props.
    pub fn with_error_page(mut self, component: Option<String>) -> Result<Self, String> {
        if let Some(bad) = component
            .as_deref()
            .filter(|c| !blok_domain::response::is_component(c))
        {
            return Err(format!(
                "blok.json inertia.errorPage \"{bad}\" is not a component name (`Errors/Show`)."
            ));
        }
        self.error_page = component;
        Ok(self)
    }

    /// Where a page route sends a visitor who is not signed in (blok.json `inertia.login`, a
    /// path on this site), instead of the 401 error page.
    pub fn with_login(mut self, path: Option<String>) -> Result<Self, String> {
        if let Some(bad) = path
            .as_deref()
            .filter(|p| !blok_domain::response::is_local_path(p))
        {
            return Err(format!(
                "blok.json inertia.login \"{bad}\" is not a path on this site (`/login`)."
            ));
        }
        self.login = path;
        Ok(self)
    }

    /// blok.json `inertia.share` and the `${env.*}` a workflow sees, so the error page (a failed
    /// or refused page, which no run of its own feeds) gets the shared props too.
    #[must_use]
    pub fn with_share(
        mut self,
        share: std::collections::BTreeMap<String, String>,
        env: Map<String, Value>,
    ) -> Self {
        self.share = share;
        self.env = Value::Object(env);
        self
    }

    /// The shared props for a page no run fed: each template rendered from the request, the
    /// signed-in user (`auth`, null when none) and the env; one that renders to nothing is left out.
    fn shared_props(&self, request: &HttpRequest, auth: &Value) -> Map<String, Value> {
        let mut scope = blok_domain::Scope::new();
        scope.set("request", crate::handler::build_request_payload(request));
        scope.set("auth", auth.clone());
        scope.set("env", self.env.clone());
        let mut out = Map::new();
        for (name, template) in &self.share {
            if let Ok(blok_domain::Lookup::Present(value)) =
                blok_domain::render_string(template, &scope, "inertia.share")
                && !value.is_null()
            {
                out.insert(name.clone(), value);
            }
        }
        out
    }

    /// Every page is encrypted in the browser's history (blok.json `inertia.encryptHistory`).
    #[must_use]
    pub fn with_encrypt_history(mut self, on: bool) -> Self {
        self.encrypt_history = on;
        self
    }

    /// Renders first visits on the server with `renderer`.
    #[must_use]
    pub fn with_ssr(mut self, renderer: Arc<dyn PageRenderer>) -> Self {
        self.ssr = Some(renderer);
        self
    }

    /// Signs the flash cookie with a key derived from `secret`, which every replica shares. The
    /// key is `HMAC(secret, "blok-inertia-flash")`, never the secret itself: the same secret
    /// signs the app's JWTs, and one key must never serve two purposes.
    #[must_use]
    pub fn with_secret(mut self, secret: &[u8]) -> Self {
        let derived = hmac::sign(
            &hmac::Key::new(hmac::HMAC_SHA256, secret),
            b"blok-inertia-flash",
        );
        self.key = Some(hmac::Key::new(hmac::HMAC_SHA256, derived.as_ref()));
        self
    }

    /// The `Set-Cookie` line that carries `saved` to the next page.
    pub(crate) fn flash_cookie(&self, saved: &Value) -> Option<String> {
        let body = B64URL.encode(saved.to_string());
        let tag = B64URL.encode(hmac::sign(self.key.as_ref()?, body.as_bytes()));
        Some(format!(
            "{FLASH_COOKIE}={body}.{tag}; Max-Age=300; {FLASH_ATTRS}"
        ))
    }

    /// What the request's flash cookie saved, if it carries one this app signed.
    fn read_flash(&self, request: &HttpRequest) -> Option<Map<String, Value>> {
        let cookies = crate::handler::request_cookies(request);
        let (body, tag) = cookies.get(FLASH_COOKIE)?.as_str()?.split_once('.')?;
        let tag = B64URL.decode(tag).ok()?;
        hmac::verify(self.key.as_ref()?, body.as_bytes(), &tag).ok()?;
        let saved = serde_json::from_slice::<Value>(&B64URL.decode(body).ok()?).ok()?;
        match saved {
            Value::Object(map) => Some(map),
            _ => None,
        }
    }

    /// The client build's version: `.blok-asset-version` beside the bundle, `""` (untracked)
    /// without one.
    /// shortcut: read on every page answer; cache by mtime if it ever shows in a profile.
    fn version(&self) -> String {
        self.assets_dir
            .as_ref()
            .and_then(|dir| std::fs::read_to_string(dir.join(VERSION_FILE)).ok())
            .map(|v| v.trim().to_owned())
            .unwrap_or_default()
    }

    /// The `<script>`/`<link>` tags that load the bundle, from `.blok-vite.json`.
    fn asset_tags(&self) -> String {
        let descriptor = self
            .assets_dir
            .as_ref()
            .and_then(|dir| std::fs::read_to_string(dir.join(DESCRIPTOR_FILE)).ok())
            .and_then(|text| serde_json::from_str::<Value>(&text).ok());
        match descriptor.as_ref().and_then(tags_for) {
            Some(tags) => format!("{}\n{tags}", page_errors_tag()),
            None => String::new(),
        }
    }
}

/// The tag of [`PAGE_ERRORS_JS`], its address naming its content so browsers may keep it for good.
fn page_errors_tag() -> &'static str {
    static TAG: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        let digest = ring::digest::digest(&ring::digest::SHA256, PAGE_ERRORS_JS.as_bytes());
        let version: String = B64URL.encode(digest).chars().take(12).collect();
        format!("<script src=\"{PAGE_ERRORS_PATH}?v={version}\"></script>")
    });
    &TAG
}

/// Attribute-safe: these values are file names and a dev server URL, not markup.
fn attr(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
}

/// The tags for a descriptor: in dev the Vite client and the entry from the dev server (with
/// React's refresh preamble first), after a build the preloads, styles and the entry.
fn tags_for(descriptor: &Value) -> Option<String> {
    let text = |key: &str| descriptor.get(key).and_then(Value::as_str);
    let list = |key: &str| -> Vec<&str> {
        descriptor
            .get(key)
            .and_then(Value::as_array)
            .map_or_else(Vec::new, |items| {
                items.iter().filter_map(Value::as_str).collect()
            })
    };
    let entry = text("entry")
        .filter(|e| !e.is_empty())?
        .trim_start_matches('/');
    let mut tags = Vec::new();
    match text("mode")? {
        "dev" => {
            let origin = text("devUrl")?.trim_end_matches('/');
            if text("framework") == Some("react") {
                tags.push(format!(
                    "<script type=\"module\">\nimport RefreshRuntime from \"{origin}/@react-refresh\"\nRefreshRuntime.injectIntoGlobalHook(window)\nwindow.$RefreshReg$ = () => {{}}\nwindow.$RefreshSig$ = () => (type) => type\nwindow.__vite_plugin_react_preamble_installed__ = true\n</script>"
                ));
            }
            tags.push(format!(
                "<script type=\"module\" src=\"{}\"></script>",
                attr(&format!("{origin}/@vite/client"))
            ));
            tags.push(format!(
                "<script type=\"module\" src=\"{}\"></script>",
                attr(&format!("{origin}/{entry}"))
            ));
        }
        "build" => {
            for file in list("imports") {
                tags.push(format!(
                    "<link rel=\"modulepreload\" href=\"{}\" />",
                    attr(&format!("/{file}"))
                ));
            }
            for file in list("css") {
                tags.push(format!(
                    "<link rel=\"stylesheet\" href=\"{}\" />",
                    attr(&format!("/{file}"))
                ));
            }
            tags.push(format!(
                "<script type=\"module\" src=\"{}\"></script>",
                attr(&format!("/{entry}"))
            ));
        }
        _ => return None,
    }
    Some(tags.join("\n"))
}

/// The page object as the body of a `<script type="application/json">`, which the browser hands
/// to `JSON.parse` as written (entities are not decoded there): `/` and `<` become JSON escapes so
/// no `</script>` or `<!--` survives, and U+2028/U+2029 are escaped for older JS parsers. Each
/// is still valid JSON for the same value.
pub fn serialize_page(page: &Value) -> String {
    page.to_string()
        .replace('/', "\\/")
        .replace('<', "\\u003C")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

/// The first visit's HTML: the shell with the app root and the page object at [`APP_MARKER`] and
/// the bundle's tags at [`ASSETS_MARKER`].
pub fn render_shell(shell: &str, page: &Value, assets: &str) -> String {
    render_shell_with(shell, page, assets, None)
}

/// [`render_shell`], with what the page's SSR rendered in place of the empty root: its markup
/// carries the page object itself, and a `<title>` in its head replaces the shell's
/// `<title data-inertia>` (one title, not two).
fn render_shell_with(shell: &str, page: &Value, assets: &str, ssr: Option<&Rendered>) -> String {
    let (head, boot) = match ssr {
        Some(rendered) => (rendered.head.join("\n"), rendered.body.clone()),
        None => (
            String::new(),
            format!(
                "<div id=\"app\"></div><script type=\"application/json\" data-page=\"app\">{}</script>",
                serialize_page(page)
            ),
        ),
    };
    let mut html = shell.to_owned();
    if head.contains("<title")
        && let Some(start) = html.find("<title data-inertia")
        && let Some(len) = html[start..].find("</title>")
    {
        html.replace_range(start..start + len + "</title>".len(), "");
    }
    html.replacen(HEAD_MARKER, &head, 1)
        .replacen(ASSETS_MARKER, assets, 1)
        .replacen(APP_MARKER, &boot, 1)
}

fn header<'a>(request: &'a HttpRequest, name: &str) -> Option<&'a str> {
    request.headers.get(name).and_then(|v| v.first())
}

/// Whether the body is a form's: posted by the browser, or by a page's form as an Inertia visit or
/// a Precognition check, which send its inputs as JSON.
pub(crate) fn from_form(request: &HttpRequest) -> bool {
    let kind = header(request, "content-type").unwrap_or_default();
    let kind = kind.trim_start().to_ascii_lowercase();
    ["application/x-www-form-urlencoded", "multipart/form-data"]
        .iter()
        .any(|form| kind.starts_with(form))
        || is_inertia(request)
        || header(request, "precognition") == Some("true")
}

fn is_inertia(request: &HttpRequest) -> bool {
    header(request, "x-inertia") == Some("true")
}

fn header_list(request: &HttpRequest, name: &str) -> Vec<String> {
    header(request, name).map_or_else(Vec::new, |raw| {
        raw.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    })
}

fn empty(status: u16, headers: Vec<(String, String)>) -> HttpAnswer {
    HttpAnswer {
        status,
        headers,
        body: Value::Null,
        from_app: false,
        cause: None,
        details: None,
        raw_body: Some(Vec::new()),
    }
}

/// A route's `redirect`: 302, or 303 after PUT, PATCH or DELETE so the browser follows with a GET
/// rather than repeating the write. An Inertia visit to a target with a `#fragment` gets 409 and
/// `X-Inertia-Redirect` (a browser drops the fragment on a 3xx), unless it is a prefetch.
pub(crate) fn redirect(
    mut headers: Vec<(String, String)>,
    to: &str,
    request: &HttpRequest,
) -> HttpAnswer {
    let prefetch = header(request, "purpose") == Some("prefetch");
    if to.contains('#') && is_inertia(request) && !prefetch {
        headers.push(("X-Inertia-Redirect".to_owned(), to.to_owned()));
        return empty(409, headers);
    }
    headers.push(("Location".to_owned(), to.to_owned()));
    let see_other =
        ["PUT", "PATCH", "DELETE"].contains(&request.method.to_ascii_uppercase().as_str());
    empty(if see_other { 303 } else { 302 }, headers)
}

/// A route's `location`: a full page load of `to`, off this site too. An Inertia visit gets 409
/// and `X-Inertia-Location` (its XHR cannot follow a redirect to another origin), anything else
/// a 302, or 303 after PUT, PATCH or DELETE.
pub(crate) fn location(
    mut headers: Vec<(String, String)>,
    to: &str,
    request: &HttpRequest,
) -> HttpAnswer {
    if is_inertia(request) {
        headers.push(("X-Inertia-Location".to_owned(), to.to_owned()));
        return empty(409, headers);
    }
    headers.push(("Location".to_owned(), to.to_owned()));
    let see_other =
        ["PUT", "PATCH", "DELETE"].contains(&request.method.to_ascii_uppercase().as_str());
    empty(if see_other { 303 } else { 302 }, headers)
}

/// What one request asks of a page: an Inertia visit or not and, on a partial reload of this
/// component, the props it names (`Partial-Data`), drops (`Partial-Except`) and resets.
pub(crate) struct Visit<'a> {
    request: &'a HttpRequest,
    component: &'a str,
    inertia: bool,
    partial: bool,
    only: Vec<String>,
    except: Vec<String>,
    except_once: Vec<String>,
    reset: Vec<String>,
    shared: Vec<String>,
    encrypt_history: Option<bool>,
    clear_history: bool,
}

impl<'a> Visit<'a> {
    pub(crate) fn of(request: &'a HttpRequest, component: &'a str) -> Self {
        let inertia = is_inertia(request);
        let partial = inertia && header(request, "x-inertia-partial-component") == Some(component);
        let list = |name: &str| {
            if partial {
                header_list(request, name)
            } else {
                Vec::new()
            }
        };
        Self {
            request,
            component,
            inertia,
            partial,
            only: list("x-inertia-partial-data"),
            except: list("x-inertia-partial-except"),
            except_once: header_list(request, "x-inertia-except-once-props"),
            reset: list("x-inertia-reset"),
            shared: Vec::new(),
            encrypt_history: None,
            clear_history: false,
        }
    }

    /// The route's `encryptHistory` (over the app's) and `clearHistory`.
    #[must_use]
    pub(crate) fn with_history(mut self, encrypt: Option<bool>, clear: bool) -> Self {
        self.encrypt_history = encrypt;
        self.clear_history = clear;
        self
    }

    /// The page's shared props (blok.json `inertia.share`), which the page object lists in
    /// `sharedProps` so the client carries them over on an instant visit.
    #[must_use]
    pub(crate) fn with_shared(mut self, keys: Vec<String>) -> Self {
        self.shared = keys;
        self
    }

    /// A partial reload that names `prop` (or a path in it), or names nothing and keeps it.
    fn asks(&self, prop: &str) -> bool {
        let names = |path: &String| path == prop || path.starts_with(&format!("{prop}."));
        self.partial
            && (self.only.is_empty() || self.only.iter().any(names))
            && !self.except.iter().any(|p| p == prop)
    }

    /// A once prop ships unless the client says it holds it; a reload that names it wins.
    fn wants_once(&self, prop: &str) -> bool {
        if self.partial && !self.only.is_empty() {
            return self.asks(prop);
        }
        !self.except_once.iter().any(|p| p == prop) && (!self.partial || self.asks(prop))
    }

    /// A reset path takes the merge label of its prop (`posts` resets `posts.data`).
    fn resets(&self, label: &str) -> bool {
        let root = label.split('.').next().unwrap_or(label);
        self.reset.iter().any(|r| r == label || r == root)
    }
}

/// `request.wants`: each deferred, optional and once prop, true when this visit ships it.
pub(crate) fn wants(component: &str, rules: &PageProps, request: &HttpRequest) -> Value {
    Value::Object(ships(&Visit::of(request, component), rules))
}

fn ships(at: &Visit, rules: &PageProps) -> Map<String, Value> {
    let mut out = Map::new();
    for prop in rules.lazy() {
        let held = rules.deferred.values().flatten().chain(&rules.optional);
        let lazy = held.into_iter().any(|p| p == prop);
        let once = rules.once.contains(prop);
        let yes = (!lazy || at.asks(prop)) && (!once || at.wants_once(prop));
        out.insert(prop.clone(), Value::Bool(yes));
    }
    out
}

/// The page object's fields besides its props: the deferred groups (a full visit announces
/// them), once entries, scroll cursors and, on a partial reload, the merge labels.
fn prop_fields(at: &Visit, rules: &PageProps, props: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    if !at.partial && !rules.deferred.is_empty() {
        out.insert("deferredProps".to_owned(), json!(rules.deferred));
    }
    let once: Map<String, Value> = rules
        .once
        .iter()
        .map(|p| (p.clone(), json!({ "prop": p, "expiresAt": null })))
        .collect();
    let scroll = scroll_props(at, rules, props);
    for (key, map) in [("onceProps", once), ("scrollProps", scroll)] {
        if !map.is_empty() {
            out.insert(key.to_owned(), Value::Object(map));
        }
    }
    if at.partial {
        out.extend(merge_labels(at, rules));
    }
    out
}

/// A scroll prop's cursors, read from its value (`{ data, previousPage, nextPage, .. }`).
fn scroll_props(at: &Visit, rules: &PageProps, props: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    for prop in &rules.scroll {
        let Some(Value::Object(value)) = props.get(prop) else {
            continue;
        };
        let field = |key: &str| value.get(key).cloned().unwrap_or(Value::Null);
        let page_name = value
            .get("pageName")
            .cloned()
            .unwrap_or_else(|| json!("page"));
        let entry = json!({
            "pageName": page_name,
            "previousPage": field("previousPage"),
            "nextPage": field("nextPage"),
            "currentPage": field("currentPage"),
            "reset": at.resets(prop),
        });
        out.insert(prop.clone(), entry);
    }
    out
}

/// Merge labels, on a partial reload only (a full visit replaces every prop) and without the
/// reset ones; a scroll prop's list appends, or goes first on the client's `prepend` intent.
fn merge_labels(at: &Visit, rules: &PageProps) -> Map<String, Value> {
    let kept = |list: &[String]| -> Vec<String> {
        list.iter().filter(|p| !at.resets(p)).cloned().collect()
    };
    let (mut merge, mut prepend) = (kept(&rules.merge), kept(&rules.prepend));
    let intent = header(at.request, "x-inertia-infinite-scroll-merge-intent");
    for prop in rules.scroll.iter().filter(|p| !at.resets(p)) {
        let label = format!("{prop}.data");
        if intent == Some("prepend") {
            prepend.push(label);
        } else {
            merge.push(label);
        }
    }
    let match_on = rules.match_on.iter().filter(|key| {
        let path = key.rsplit_once('.').map_or(key.as_str(), |(path, _)| path);
        !at.resets(path)
    });
    let mut out = Map::new();
    for (key, list) in [
        ("mergeProps", merge),
        ("prependProps", prepend),
        ("deepMergeProps", kept(&rules.deep_merge)),
        ("matchPropsOn", match_on.cloned().collect()),
    ] {
        if !list.is_empty() {
            out.insert(key.to_owned(), json!(list));
        }
    }
    out
}

/// The page object's history flags and the shared props it carries, each only when it applies.
fn page_flags(
    at: &Visit,
    setup: &Inertia,
    props: &Map<String, Value>,
    cleared: bool,
) -> Map<String, Value> {
    let mut out = Map::new();
    if at.encrypt_history.unwrap_or(setup.encrypt_history) {
        out.insert("encryptHistory".to_owned(), Value::Bool(true));
    }
    if at.clear_history || cleared {
        out.insert("clearHistory".to_owned(), Value::Bool(true));
    }
    let shared: Vec<&String> = at
        .shared
        .iter()
        .filter(|k| props.contains_key(*k))
        .collect();
    if !shared.is_empty() {
        out.insert("sharedProps".to_owned(), json!(shared));
    }
    out
}

/// A page route's answer, from the run's answer (its status, headers and `result`, the props).
pub(crate) fn page(
    ans: HttpAnswer,
    at: &Visit,
    rules: &PageProps,
    url: &str,
    setup: &Inertia,
    log: &dyn Logger,
) -> HttpAnswer {
    let (request, component) = (at.request, at.component);
    let version = setup.version();
    let mut headers = ans.headers;
    let stale = header(request, "x-inertia-version").is_some_and(|v| v != version);
    if at.inertia && request.method.eq_ignore_ascii_case("GET") && stale {
        // No `X-Inertia` here: the client reads a 409 carrying it as a protocol error.
        headers.push(("X-Inertia-Location".to_owned(), url.to_owned()));
        headers.push(("X-Inertia-Version".to_owned(), version));
        return empty(409, headers);
    }
    let props = match ans.body {
        Value::Object(props) => props,
        Value::Null => Map::new(),
        _ => return not_an_object(component),
    };
    let mut props = narrow(props, at);
    for (prop, ships) in ships(at, rules) {
        if ships == Value::Bool(false) {
            props.remove(&prop);
        }
    }
    let (flash, cleared) = take_flash(at, setup, &mut props, &mut headers);
    let mut page = prop_fields(at, rules, &props);
    page.extend(page_flags(at, setup, &props, cleared));
    if let Some(flash) = flash {
        page.insert("flash".to_owned(), flash);
    }
    page.extend([
        ("component".to_owned(), json!(component)),
        ("props".to_owned(), Value::Object(props)),
        ("url".to_owned(), json!(url)),
        ("version".to_owned(), json!(version)),
    ]);
    let page = Value::Object(page);
    headers.push(("Vary".to_owned(), "X-Inertia".to_owned()));
    if at.inertia {
        headers.push(("X-Inertia".to_owned(), "true".to_owned()));
        return HttpAnswer {
            status: ans.status,
            headers,
            body: page,
            raw_body: None,
            from_app: false,
            cause: None,
            details: None,
        };
    }
    let assets = setup.asset_tags();
    if assets.is_empty() {
        warn_no_assets(setup, log);
    }
    headers.push((
        "Content-Type".to_owned(),
        "text/html; charset=utf-8".to_owned(),
    ));
    let html = render_shell(&setup.shell, &page, &assets);
    // The page object stays in `body` (the HTML in `raw_body` is what goes out) for `server_render`.
    HttpAnswer {
        status: ans.status,
        headers,
        body: page,
        raw_body: Some(html.into_bytes()),
        from_app: false,
        cause: None,
        details: None,
    }
}

/// A first visit's page rendered on the server by the app's [`PageRenderer`], if it has one and
/// it renders; any other answer goes out as it is.
pub(crate) async fn server_render(
    ans: HttpAnswer,
    setup: &Inertia,
    log: &dyn Logger,
) -> HttpAnswer {
    let Some(renderer) = &setup.ssr else {
        return ans;
    };
    if ans.raw_body.is_none() || ans.body.get("component").is_none() {
        return ans;
    }
    let ssr = match renderer.render(&ans.body).await {
        Ok(Some(ssr)) => ssr,
        Ok(None) => return ans,
        Err(e) => {
            // Once per component: a production app with no SSR server running would log each visit.
            static FAILED: std::sync::Mutex<std::collections::BTreeSet<String>> =
                std::sync::Mutex::new(std::collections::BTreeSet::new());
            let component = ans.body["component"].as_str().unwrap_or_default();
            let first = FAILED
                .lock()
                .is_ok_and(|mut seen| seen.insert(component.to_owned()));
            if !first {
                return ans;
            }
            log.error(&format!(
                "Inertia: SSR of page \"{component}\" failed, so the browser renders it: {e}"
            ));
            return ans;
        }
    };
    let html = render_shell_with(&setup.shell, &ans.body, &setup.asset_tags(), Some(&ssr));
    HttpAnswer {
        raw_body: Some(html.into_bytes()),
        ..ans
    }
}

/// What the flash cookie saved for this page: its messages (the page object's `flash`), a
/// failed form's errors as `errors`, under the form's error bag if it named one, and whether the
/// last page asked to clear the history. The cookie is spent, unless this is a prefetch.
fn take_flash(
    at: &Visit,
    setup: &Inertia,
    props: &mut Map<String, Value>,
    headers: &mut Vec<(String, String)>,
) -> (Option<Value>, bool) {
    if header(at.request, "purpose") == Some("prefetch") {
        return (None, false);
    }
    let Some(mut saved) = setup.read_flash(at.request) else {
        return (None, false);
    };
    let spent = format!("{FLASH_COOKIE}=; Max-Age=0; {FLASH_ATTRS}");
    headers.push(("Set-Cookie".to_owned(), spent));
    if let Some(errors) = saved.remove("errors") {
        let errors = match saved.remove("bag") {
            Some(Value::String(bag)) => Value::Object(Map::from_iter([(bag, errors)])),
            _ => errors,
        };
        props.insert("errors".to_owned(), errors);
    }
    let cleared = saved.remove("clearHistory") == Some(Value::Bool(true));
    let flash = saved
        .remove("flash")
        .filter(|f| f.as_object().is_some_and(|m| !m.is_empty()));
    (flash, cleared)
}

/// A page app's failed run. A form an Inertia visit sent (not a GET) that failed with 400, 409
/// or 422 goes back where it came from, its message kept for that page as `errors.<field>` (the
/// fail's `field`, else its code); a page route, or any Inertia visit, renders the app's error
/// page; a browser's first visit to a failed page without one gets plain HTML, not JSON.
pub(crate) fn failed(
    ans: HttpAnswer,
    err: &BlokError,
    route_page: Option<&(String, PageProps)>,
    request: &HttpRequest,
    (setup, url, auth): (&Inertia, &str, &Value),
    log: &dyn Logger,
) -> HttpAnswer {
    let inertia = is_inertia(request);
    let get = ["GET", "HEAD"].contains(&request.method.to_ascii_uppercase().as_str());
    if inertia && !get && [400, 409, 422].contains(&ans.status) {
        return back_with_errors(ans, err, request, setup);
    }
    if let Some((component, rules)) = route_page
        && let Some(rescued) = rescued(request, component, rules)
    {
        log.error(&format!(
            "Inertia: deferred props {} of page \"{component}\" failed ({}); the page keeps going without them",
            rescued.join(", "),
            err.code
        ));
        let at = Visit::of(request, component);
        let ans = HttpAnswer::json(200, json!({}));
        let mut ans = page(ans, &at, rules, url, setup, log);
        if let Value::Object(page) = &mut ans.body {
            page.insert("rescuedProps".to_owned(), json!(rescued));
        }
        return ans;
    }
    let page_route = route_page.is_some();
    if !(page_route || inertia) {
        return ans;
    }
    error_page(ans, request, (setup, url, auth), log)
}

/// A page app's request refused before its run (not signed in, not allowed): a page route, or
/// any Inertia visit, not signed in goes to blok.json `inertia.login` when the app has one (never
/// from the login page itself, nor once the two keep sending the browser to each other, see
/// [`crate::sign_in`]); otherwise it renders the error page, or plain HTML. `refusal` is why the
/// session it carried was refused.
pub(crate) fn refused(
    mut ans: HttpAnswer,
    page_route: bool,
    request: &HttpRequest,
    (setup, url, refusal): (&Inertia, &str, Option<&str>),
    log: &dyn Logger,
) -> HttpAnswer {
    if !(page_route || is_inertia(request)) {
        return ans;
    }
    let path = url.split(['?', '#']).next().unwrap_or(url);
    if ans.status == 401
        && let Some(login) = setup.login.as_deref().filter(|l| *l != path)
    {
        match crate::sign_in::to_login(request, (setup, login, url), refusal, log) {
            Ok(redirected) => return redirected,
            Err(stopped) => ans = stopped,
        }
    }
    error_page(ans, request, (setup, url, &Value::Null), log)
}

/// The deferred props a failed partial reload asked for, when it asked for nothing else: the
/// run computed only them, so their failure leaves the page as it is (`rescuedProps`), as Inertia
/// v3 rescues a deferred prop that throws.
fn rescued(request: &HttpRequest, component: &str, rules: &PageProps) -> Option<Vec<String>> {
    let at = Visit::of(request, component);
    let deferred: Vec<&String> = rules.deferred.values().flatten().collect();
    let only_deferred =
        at.partial && !at.only.is_empty() && at.only.iter().all(|p| deferred.contains(&p));
    only_deferred.then(|| at.only.clone())
}

/// A browser's visit to a path no route or file serves, in a page app with an error page: that
/// page with status 404 (rendered on the server when the app has SSR); `None` without one.
pub async fn not_found(
    setup: &Inertia,
    request: &HttpRequest,
    url: &str,
    log: &dyn Logger,
) -> Option<HttpAnswer> {
    setup.error_page.as_ref()?;
    let ans = HttpAnswer::json(
        404,
        json!({ "error": "not_found", "message": "This page does not exist." }),
    );
    let ans = error_page(ans, request, (setup, url, &Value::Null), log);
    Some(server_render(ans, setup, log).await)
}

/// A failed or refused page: the app's error page with `{ status, error, message }`, else plain
/// HTML for a browser's first visit, else (an Inertia visit) the answer as it is.
fn error_page(
    ans: HttpAnswer,
    request: &HttpRequest,
    (setup, url, auth): (&Inertia, &str, &Value),
    log: &dyn Logger,
) -> HttpAnswer {
    let inertia = is_inertia(request);
    match &setup.error_page {
        Some(component) => {
            let mut props = json!({
                "status": ans.status,
                "error": ans.body.get("error"),
                "message": ans.body.get("message"),
            });
            if let Some(login) = ans.body.get("login") {
                props["login"] = login.clone();
            }
            let shared = setup.shared_props(request, auth);
            let keys: Vec<String> = shared.keys().cloned().collect();
            if let Value::Object(map) = &mut props {
                for (name, value) in shared {
                    map.entry(name).or_insert(value);
                }
            }
            let at = Visit::of(request, component).with_shared(keys);
            let ans = HttpAnswer {
                body: props,
                raw_body: None,
                ..ans
            };
            page(ans, &at, &PageProps::default(), url, setup, log)
        }
        None if !inertia => error_html(ans),
        None => ans,
    }
}

/// A form an Inertia visit sent whose body the route's schema refused (422 with `fields`): back
/// to the page that sent it, each field's problem as `errors.<field>`.
pub(crate) fn refused_form(ans: HttpAnswer, request: &HttpRequest, setup: &Inertia) -> HttpAnswer {
    let get = ["GET", "HEAD"].contains(&request.method.to_ascii_uppercase().as_str());
    let fields = match ans.body.get("fields") {
        Some(Value::Object(fields)) if ans.status == 422 && is_inertia(request) && !get => {
            fields.clone()
        }
        _ => return ans,
    };
    back_with(ans.headers, fields, request, setup)
}

fn back_with_errors(
    ans: HttpAnswer,
    err: &BlokError,
    request: &HttpRequest,
    setup: &Inertia,
) -> HttpAnswer {
    let errors = form_errors(&ans, err);
    back_with(ans.headers, errors, request, setup)
}

fn back_with(
    headers: Vec<(String, String)>,
    errors: Map<String, Value>,
    request: &HttpRequest,
    setup: &Inertia,
) -> HttpAnswer {
    let mut saved = json!({ "errors": Value::Object(errors) });
    if let Some(bag) = header(request, "x-inertia-error-bag") {
        saved["bag"] = json!(bag);
    }
    let mut headers = headers;
    if let Some(line) = setup.flash_cookie(&saved) {
        headers.push(("Set-Cookie".to_owned(), line));
    }
    redirect(headers, &back(request), request)
}

/// A failed form's errors, field to message: each field the request was missing (a form
/// sends `""` for an empty input, which counts as given), else the fail's `field`, else its code.
fn form_errors(ans: &HttpAnswer, err: &BlokError) -> Map<String, Value> {
    let details = err.extra.as_ref().and_then(|x| x.details.as_ref());
    let message = ans.body.get("message").cloned().unwrap_or(Value::Null);
    let missing: Vec<&str> = details
        .and_then(|d| d.get("missing"))
        .and_then(Value::as_array)
        .map(|paths| {
            paths
                .iter()
                .filter_map(Value::as_str)
                .filter_map(|p| p.strip_prefix("body."))
                .collect()
        })
        .unwrap_or_default();
    if !missing.is_empty() {
        return missing
            .into_iter()
            .map(|field| {
                (
                    field.to_owned(),
                    json!(format!("The {field} field is required.")),
                )
            })
            .collect();
    }
    let field = details
        .and_then(|d| d.get("field"))
        .and_then(Value::as_str)
        .unwrap_or(&err.code);
    Map::from_iter([(field.to_owned(), message)])
}

/// Where a failed form goes back to: the page that sent it (`Referer`, on this host), else `/`.
fn back(request: &HttpRequest) -> String {
    let referer = header(request, "referer").unwrap_or("/");
    let host = header(request, "host").unwrap_or_default();
    let path = match ["https://", "http://"]
        .iter()
        .find_map(|scheme| referer.strip_prefix(scheme))
    {
        Some(rest) if !host.is_empty() => rest.strip_prefix(host),
        Some(_) => None,
        None => Some(referer),
    };
    path.filter(|p| blok_domain::response::is_local_path(p))
        .unwrap_or("/")
        .to_owned()
}

/// A failed page as plain HTML, for a browser's first visit when the app has no error page.
fn error_html(ans: HttpAnswer) -> HttpAnswer {
    let text = |key: &str| ans.body.get(key).and_then(Value::as_str);
    let message = text("message").unwrap_or("The request failed.");
    let html = plain_page(ans.status, message, text("login"));
    let mut headers = ans.headers;
    headers.push((
        "Content-Type".to_owned(),
        "text/html; charset=utf-8".to_owned(),
    ));
    HttpAnswer {
        status: ans.status,
        headers,
        body: Value::Null,
        raw_body: Some(html.into_bytes()),
        from_app: false,
        cause: None,
        details: None,
    }
}

/// The error page of an app that has none: what happened, and a way out (sign in, try again when
/// that may help, or the home page). It reads well without its style, which a strict CSP refuses.
pub fn plain_page(status: u16, message: &str, login: Option<&str>) -> String {
    let title = match status {
        401 => "Sign in to see this page",
        403 => "You do not have access to this page",
        404 => "Page not found",
        429 => "Too many tries in a row",
        _ => "Something went wrong",
    };
    let way_out = match login {
        Some(login) => format!("<a href=\"{}\">Sign in</a>", attr(login)),
        None if status >= 500 || status == 429 => "<a href=\"\">Try again</a>".to_owned(),
        None => "<a href=\"/\">Go to the home page</a>".to_owned(),
    };
    format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head><meta charset=\"utf-8\" /><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\" /><title>{title}</title>\n<style>{PLAIN_STYLE}</style></head>\n<body><main><h1>{title}</h1><p>{}</p><p>{way_out}</p><small>{status}</small></main></body>\n</html>\n",
        text_escape(message)
    )
}

const PLAIN_STYLE: &str = ":root{color-scheme:light dark}body{font:1rem/1.5 system-ui,sans-serif;margin:0}main{max-width:32rem;margin:20vh auto 0;padding:0 1.5rem}h1{font-size:1.5rem;line-height:1.25;margin:0 0 .5rem}p{margin:0 0 1rem;overflow-wrap:anywhere}a{color:inherit;font-weight:600;text-underline-offset:.25em}small{opacity:.65}";

fn text_escape(text: &str) -> String {
    attr(text).replace('>', "&gt;").replace('\'', "&#39;")
}

/// A page app refuses a write that another site's page sent (CSRF), as Go's
/// `CrossOriginProtection` does: a browser says where a request comes from in `Sec-Fetch-Site`,
/// or else in `Origin`; a client that sends neither (curl, a server) is no browser and passes.
pub(crate) fn cross_origin(request: &HttpRequest) -> Option<HttpAnswer> {
    let method = request.method.to_ascii_uppercase();
    if ["GET", "HEAD", "OPTIONS"].contains(&method.as_str()) {
        return None;
    }
    let allowed = match header(request, "sec-fetch-site") {
        Some(site) => site == "same-origin" || site == "none",
        None => header(request, "origin").is_none_or(|origin| {
            let host = origin.split_once("://").map_or(origin, |(_, h)| h);
            header(request, "host") == Some(host)
        }),
    };
    (!allowed).then(|| {
        HttpAnswer::json(
            403,
            json!({ "error": "cross_origin_request", "message": "A page on another site sent this request." }),
        )
    })
}

fn not_an_object(component: &str) -> HttpAnswer {
    let message = format!("The page {component}'s result is its props, so it must be an object.");
    HttpAnswer::json(
        500,
        json!({ "error": "invalid_output", "message": message }),
    )
}

/// The props a partial reload of this component asked for: `Partial-Data` keeps those paths,
/// then `Partial-Except` drops paths; `errors` (`{}` when none) always ships.
fn narrow(mut props: Map<String, Value>, at: &Visit) -> Map<String, Value> {
    let errors = props.remove("errors").unwrap_or_else(|| json!({}));
    let mut out = if at.partial {
        let mut kept = if at.only.is_empty() {
            props
        } else {
            pick(&props, &at.only)
        };
        for path in &at.except {
            remove(&mut kept, path);
        }
        kept
    } else {
        props
    };
    out.insert("errors".to_owned(), errors);
    out
}

/// The dot paths (`auth.user`) of `source` that exist, in a new object.
fn pick(source: &Map<String, Value>, paths: &[String]) -> Map<String, Value> {
    let mut out = Map::new();
    for path in paths {
        let keys: Vec<&str> = path.split('.').collect();
        if let Some(value) = get_path(source, &keys) {
            set_path(&mut out, &keys, value.clone());
        }
    }
    out
}

fn get_path<'a>(source: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    let (first, rest) = keys.split_first()?;
    let value = source.get(*first)?;
    match rest {
        [] => Some(value),
        _ => get_path(value.as_object()?, rest),
    }
}

fn set_path(target: &mut Map<String, Value>, keys: &[&str], value: Value) {
    let Some((first, rest)) = keys.split_first() else {
        return;
    };
    if rest.is_empty() {
        target.insert((*first).to_owned(), value);
        return;
    }
    let slot = target
        .entry((*first).to_owned())
        .or_insert_with(|| Value::Object(Map::new()));
    if !slot.is_object() {
        *slot = Value::Object(Map::new());
    }
    if let Value::Object(next) = slot {
        set_path(next, rest, value);
    }
}

fn remove(target: &mut Map<String, Value>, path: &str) {
    let mut keys: Vec<&str> = path.split('.').collect();
    let Some(last) = keys.pop() else { return };
    let mut cursor = target;
    for key in keys {
        match cursor.get_mut(key) {
            Some(Value::Object(next)) => cursor = next,
            _ => return,
        }
    }
    cursor.remove(last);
}

/// A shell with no bundle tags renders a blank page; say so once per process.
fn warn_no_assets(setup: &Inertia, log: &dyn Logger) {
    static WARNED: AtomicBool = AtomicBool::new(false);
    if !WARNED.swap(true, Ordering::Relaxed) {
        let dir = setup
            .assets_dir
            .as_ref()
            .map_or_else(|| "(none)".to_owned(), |d| d.display().to_string());
        log.error(&format!(
            "Inertia: no {DESCRIPTOR_FILE} in {dir}, so the page loads no JavaScript and renders blank. Run the client's `vite` (dev) or `vite build` with the BLOK Vite plugin."
        ));
    }
}
