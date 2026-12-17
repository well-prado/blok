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
//! shortcut: no shared props, flash, error bags or SSR yet; they come in the next parts of the
//! port. `encryptHistory`, `clearHistory` and expiring once props are left out until an app asks.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use blok_domain::PageProps;
use blok_engine::Logger;
use serde_json::{Map, Value, json};

use crate::handler::{HttpAnswer, HttpRequest};

/// Where the shell takes the page's `<head>` tags (SSR, later).
pub const HEAD_MARKER: &str = "<!--blok:head-->";
/// Where the shell takes the client bundle's `<script>` and `<link>` tags.
pub const ASSETS_MARKER: &str = "<!--blok:assets-->";
/// Where the shell takes the app root and the page object.
pub const APP_MARKER: &str = "<!--blok:app-->";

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

/// The app's Inertia setup: its HTML shell and where its client build lives.
#[derive(Debug, Clone)]
pub struct Inertia {
    shell: String,
    assets_dir: Option<PathBuf>,
}

impl Default for Inertia {
    fn default() -> Self {
        Self {
            shell: DEFAULT_SHELL.to_owned(),
            assets_dir: None,
        }
    }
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
        Ok(Self { shell, assets_dir })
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
        descriptor.as_ref().and_then(tags_for).unwrap_or_default()
    }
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
    let boot = format!(
        "<div id=\"app\"></div><script type=\"application/json\" data-page=\"app\">{}</script>",
        serialize_page(page)
    );
    shell
        .replacen(HEAD_MARKER, "", 1)
        .replacen(ASSETS_MARKER, assets, 1)
        .replacen(APP_MARKER, &boot, 1)
}

fn header<'a>(request: &'a HttpRequest, name: &str) -> Option<&'a str> {
    request.headers.get(name).and_then(|v| v.first())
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
        }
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
    let mut page = prop_fields(at, rules, &props);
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
    HttpAnswer {
        status: ans.status,
        headers,
        body: Value::Null,
        raw_body: Some(html.into_bytes()),
    }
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
