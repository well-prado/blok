//! The Inertia v3 protocol (<https://inertiajs.com/docs/v3/core-concepts/the-protocol>), ported
//! from BLOK 2's `@blokjs/inertia`. A route with `"response": { "page": "Orders/Show" }` answers
//! a first visit with the HTML shell, the page object in a JSON `<script>`, and an Inertia visit
//! (`X-Inertia: true`) with the page object alone; both vary on `X-Inertia`. A GET from a client
//! built on other assets gets 409 and reloads. A partial reload of the same component narrows the
//! props with `X-Inertia-Partial-Data` and `X-Inertia-Partial-Except`; `errors` always ships.
//!
//! shortcut: no shared props, flash, error bags, deferred, merge, once or scroll props, and no SSR
//! yet; they come back from BLOK 2 in the next parts of the port.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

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

/// A page route's answer, from the run's answer (its status, headers and `result`, the props).
pub(crate) fn page(
    ans: HttpAnswer,
    component: &str,
    request: &HttpRequest,
    url: &str,
    setup: &Inertia,
    log: &dyn Logger,
) -> HttpAnswer {
    let version = setup.version();
    let mut headers = ans.headers;
    let stale = header(request, "x-inertia-version").is_some_and(|v| v != version);
    if is_inertia(request) && request.method.eq_ignore_ascii_case("GET") && stale {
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
    let page = json!({
        "component": component,
        "props": narrow(props, component, request),
        "url": url,
        "version": version,
    });
    headers.push(("Vary".to_owned(), "X-Inertia".to_owned()));
    if is_inertia(request) {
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
fn narrow(
    mut props: Map<String, Value>,
    component: &str,
    request: &HttpRequest,
) -> Map<String, Value> {
    let errors = props.remove("errors").unwrap_or_else(|| json!({}));
    let partial =
        is_inertia(request) && header(request, "x-inertia-partial-component") == Some(component);
    let mut out = if partial {
        let only = header_list(request, "x-inertia-partial-data");
        let mut kept = if only.is_empty() {
            props
        } else {
            pick(&props, &only)
        };
        for path in header_list(request, "x-inertia-partial-except") {
            remove(&mut kept, &path);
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
