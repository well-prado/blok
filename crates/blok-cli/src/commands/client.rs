//! A page app's client: `client/`, a Vite project with the BLOK Inertia plugin
//! (`@blokjs/inertia-client/vite`) that builds into `public/`. `blokctl add spa` writes it,
//! `blokctl dev` runs its Vite beside the server, and the `deploy init` Dockerfile builds it in a
//! stage of its own. With an SSR entry (`src/ssr.tsx`) the build also writes an SSR bundle,
//! which `blokctl serve` runs with bun beside itself.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use blok_domain::BlokError;
use blok_http::{PageRenderer, Rendered};
use serde_json::Value;

use crate::project::cli_io;

pub(crate) const PACKAGE_JSON: &str = r#"{
  "name": "client",
  "private": true,
  "type": "module",
  "scripts": {
    "dev": "vite",
    "build": "vite build && bun run build:ssr",
    "build:ssr": "test ! -f src/ssr.tsx || vite build --ssr src/ssr.tsx"
  },
  "dependencies": {
    "@inertiajs/react": "^3.0.0",
    "react": "^19.0.0",
    "react-dom": "^19.0.0"
  },
  "devDependencies": {
    "@blokjs/inertia-client": "^2.5.5",
    "@inertiajs/core": "^3.0.0",
    "@inertiajs/vite": "^3.0.0",
    "@types/react": "^19.0.0",
    "@types/react-dom": "^19.0.0",
    "@vitejs/plugin-react": "^5.0.0",
    "typescript": "^5.8.0",
    "vite": "^8.0.0"
  }
}
"#;

const VITE_CONFIG: &str = r#"import { blokInertia } from "@blokjs/inertia-client/vite";
import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

// The build goes to the project's public/, where `blokctl dev` and `blokctl serve` read it. In
// dev the plugin tells the server's HTML shell to load the app from this Vite (hot reload).
// With src/ssr.tsx, `bun run build` also bundles it, packages included, into
// ../.blok/build/ssr/ssr.js, which `blokctl serve` runs with bun on 127.0.0.1.
export default defineConfig(({ isSsrBuild }) => ({
  plugins: [
    react(),
    ...blokInertia({
      pages: { path: "src/pages", extension: [".tsx"] },
      ssr: { host: "127.0.0.1" },
    }),
  ],
  build: isSsrBuild
    ? { outDir: "../.blok/build/ssr", emptyOutDir: true }
    : { outDir: "../public", emptyOutDir: false },
  ssr: isSsrBuild ? { noExternal: true } : undefined,
}));
"#;

// Vite reads the entry from here; the page itself is the BLOK server's HTML shell.
const INDEX_HTML: &str = r#"<!doctype html>
<html lang="en">
  <head>
    <meta charset="utf-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1" />
  </head>
  <body>
    <div id="app"></div>
    <script type="module" src="/src/main.tsx"></script>
  </body>
</html>
"#;

const TSCONFIG: &str = r#"{
  "compilerOptions": {
    "target": "ES2022",
    "module": "ESNext",
    "moduleResolution": "bundler",
    "jsx": "react-jsx",
    "strict": true,
    "skipLibCheck": true,
    "noEmit": true,
    "types": ["vite/client"]
  },
  "include": ["src", "../.blok/pages.d.ts"]
}
"#;

const MAIN_TSX: &str = r#"import { createInertiaApp } from "@inertiajs/react";

// No `resolve`: the BLOK Vite plugin (through @inertiajs/vite) finds src/pages/**/*.tsx. No
// `setup` either: Inertia mounts the app itself, and hydrates a page the server rendered (SSR)
// rather than rendering it again.
void createInertiaApp({});
"#;

/// The home page `add spa` writes.
pub(crate) const HOME_TSX: &str = r#"// The props are what workflows/v1/home/home.json returns (`BlokPages["Home"]`, .blok/pages.d.ts).
export default function Home({ greeting }: BlokPages["Home"]) {
  return (
    <main>
      <h1>{greeting}</h1>
    </main>
  );
}
"#;

/// The component `add spa` names in blok.json `inertia.errorPage`.
const ERROR_PAGE: &str = "Error";

const ERROR_TSX: &str = r#"import { Head } from "@inertiajs/react";

// Every failed or missing page renders here (blok.json `inertia.errorPage`): make it look like your app.
// When the app does not answer at all, the server's own notice shows instead: its colors are the CSS
// properties --blok-notice-bg, -text, -accent, -accent-text, -border, -focus and -radius.
const TITLES: Record<number, string> = {
  401: "Sign in to see this page",
  403: "You do not have access to this page",
  404: "Page not found",
  429: "Too many tries in a row",
};

type Props = { status: number; error?: string; message?: string; login?: string };

export default function Error({ status, message, login }: Props) {
  const title = TITLES[status] ?? "Something went wrong";
  const retry = status >= 500 || status === 429;
  return (
    <main>
      <Head title={title} />
      <h1>{title}</h1>
      {message && <p>{message}</p>}
      <p>
        {login ? (
          <a href={login}>Sign in</a>
        ) : retry ? (
          <button type="button" onClick={() => location.reload()}>Try again</button>
        ) : (
          <a href="/">Go to the home page</a>
        )}
      </p>
    </main>
  );
}
"#;

const HOME_WORKFLOW: &str = r#"{
  "$schema": "../../../.blok/project-workflow.schema.json",
  "name": "home",
  "description": "Shows the home page.",
  "version": "1.0.0",
  "trigger": { "http": { "method": "GET", "path": "/" } },
  "steps": [
    { "name": "props", "node": "data/map@1", "inputs": { "greeting": "Hello from BLOK" } }
  ],
  "result": "${props}",
  "response": { "page": "Home" }
}
"#;

/// What the client build writes into `public/` and its packages: none of it belongs in git.
const IGNORED: [&str; 6] = [
    "client/node_modules/",
    "public/index.html",
    "public/assets/",
    "public/.vite/",
    "public/.blok-*",
    "public/pages.json",
];

/// Whether the project has a client to run and build.
pub(crate) fn has_client(project_dir: &Path) -> bool {
    project_dir.join("client/package.json").is_file()
}

/// `blokctl add spa`: the React client in `client/` and a home page at `/`.
pub fn cmd_add_spa(project_dir: &Path, force: bool) -> Result<String, BlokError> {
    let files = [
        ("client/package.json", PACKAGE_JSON),
        ("client/vite.config.ts", VITE_CONFIG),
        ("client/index.html", INDEX_HTML),
        ("client/tsconfig.json", TSCONFIG),
        ("client/src/main.tsx", MAIN_TSX),
        ("client/src/pages/Home.tsx", HOME_TSX),
        ("client/src/pages/Error.tsx", ERROR_TSX),
    ];
    if !force && let Some((taken, _)) = files.iter().find(|(p, _)| project_dir.join(p).exists()) {
        return Err(BlokError::invalid_input(
            format!("{taken} already exists; --force writes the client over it."),
            "cli.add_spa",
        ));
    }
    let home = "workflows/v1/home/home.json";
    let with_home = !project_dir.join(home).exists();
    let home_file = with_home.then_some((home, HOME_WORKFLOW));
    for (rel, text) in files.into_iter().chain(home_file) {
        let path = project_dir.join(rel);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| cli_io("create client folder", &e))?;
        }
        std::fs::write(&path, text).map_err(|e| cli_io("write client file", &e))?;
    }
    keep_from_git(project_dir, &IGNORED)?;
    set_error_page(project_dir)?;
    // The home page's props type (`BlokPages["Home"]`), before the first `blokctl dev`.
    if let Ok(loaded) = crate::project::load_project_units(project_dir) {
        let contracts = crate::project::with_system_contracts(&loaded.contracts);
        let (_, shapes) = blok_domain::check_workflows(&loaded.workflows, &contracts);
        crate::workflow_types::write_page_types(project_dir, &loaded.workflows, &shapes)?;
    }
    let home_line = if with_home {
        "a home page at / (workflows/v1/home/home.json)"
    } else {
        "no home page (workflows/v1/home/home.json was already there)"
    };
    Ok(format!(
        "Added the page app client in client/ (React, Vite and the BLOK Inertia plugin) and {home_line}.\nNext: `bun install` in client/, then `blokctl dev` runs its Vite too; `bun run build` there writes public/ for `blokctl serve`.\n"
    ))
}

/// Names the error page in blok.json, unless the app already has one.
fn set_error_page(project_dir: &Path) -> Result<(), BlokError> {
    let Ok(mut project) = crate::project::BlokProjectConfig::load(project_dir) else {
        return Ok(());
    };
    if project.inertia.error_page.is_some() {
        return Ok(());
    }
    project.inertia.error_page = Some(ERROR_PAGE.to_owned());
    project.save(project_dir)
}

/// Adds to the project's `.gitignore` those of `lines` it does not have.
pub(crate) fn keep_from_git(project_dir: &Path, lines: &[&str]) -> Result<(), BlokError> {
    let path = project_dir.join(".gitignore");
    let mut text = std::fs::read_to_string(&path).unwrap_or_default();
    for line in lines {
        if !text.lines().any(|l| l.trim() == *line) {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(line);
            text.push('\n');
        }
    }
    std::fs::write(&path, text).map_err(|e| cli_io("write .gitignore", &e))
}

/// [`start`], and why it did not on stderr and in Studio.
pub(crate) fn start_dev(
    project_dir: &Path,
    port: u16,
    studio: Option<&super::studio_files::Files>,
) -> Option<tokio::process::Child> {
    start(project_dir, port).unwrap_or_else(|why| {
        eprintln!("  Client:  not started; {why}");
        if let Some(studio) = studio {
            studio.no_client(why);
        }
        None
    })
}

/// Starts `bun run dev` in `client/`, its proxy pointed at the server on `port`; `None` when there
/// is no client, and why when its packages are not installed or bun is missing.
fn start(project_dir: &Path, port: u16) -> Result<Option<tokio::process::Child>, String> {
    if !has_client(project_dir) {
        return Ok(None);
    }
    let dir = project_dir.join("client");
    if !dir.join("node_modules").is_dir() {
        return Err("run `bun install` in client/ first".to_owned());
    }
    save_build(project_dir);
    let mut bun = tokio::process::Command::new("bun");
    bun.args(["run", "dev"])
        .current_dir(&dir)
        .env("BLOK_URL", format!("http://127.0.0.1:{port}"));
    match spawn_group(&mut bun) {
        Ok(child) => {
            eprintln!(
                "  Client:  Vite (bun run dev in client/), hot reload through this server's pages"
            );
            Ok(Some(child))
        }
        Err(e) => Err(format!("`bun run dev` in client/: {e}")),
    }
}

/// Spawns `cmd` as the leader of a process group of its own: `bun run dev` starts Vite as a
/// child of its own, which a kill of `bun` alone would leave running on its port.
fn spawn_group(cmd: &mut tokio::process::Command) -> std::io::Result<tokio::process::Child> {
    #[cfg(unix)]
    cmd.process_group(0);
    cmd.stdin(Stdio::null()).kill_on_drop(true).spawn()
}

/// Stops the client's Vite: SIGTERM to its whole group, so Vite closes and removes its dev
/// descriptor itself. One that did not get to (killed after 3 s) leaves it behind, pointing
/// `serve` at a Vite that is gone, so it goes here.
pub(crate) async fn stop_dev(child: Option<tokio::process::Child>, project_dir: &Path) {
    let Some(child) = child else { return };
    stop_group(child).await;
    let descriptor = project_dir.join("public/.blok-vite.json");
    let dev = std::fs::read_to_string(&descriptor).is_ok_and(|t| t.contains("\"mode\": \"dev\""));
    if dev {
        let _ = std::fs::remove_file(descriptor);
    }
    // Likewise the SSR URL Vite wrote for itself: `serve` would post every page to a Vite that is gone.
    let ssr_url = project_dir.join("public/.blok-ssr-url");
    if std::fs::read_to_string(&ssr_url).is_ok_and(|t| t.contains("/__inertia_ssr")) {
        let _ = std::fs::remove_file(ssr_url);
    }
    restore_build(project_dir);
}

/// The client build's files Vite's dev server writes over in `public/`, and where `dev` keeps
/// them meanwhile, so `serve` after `dev` still finds the build.
const BUILD_FILES: [&str; 2] = [".blok-vite.json", ".blok-ssr-url"];
const SAVED_BUILD: &str = ".blok/build/client-saved";

/// Keeps a copy of the build's descriptor and SSR URL before Vite's dev server replaces them.
fn save_build(project_dir: &Path) {
    let descriptor = project_dir.join("public/.blok-vite.json");
    let built =
        std::fs::read_to_string(&descriptor).is_ok_and(|t| !t.contains("\"mode\": \"dev\""));
    if !built {
        return;
    }
    let saved = project_dir.join(SAVED_BUILD);
    if std::fs::create_dir_all(&saved).is_err() {
        return;
    }
    for file in BUILD_FILES {
        let _ = std::fs::remove_file(saved.join(file));
        let _ = std::fs::copy(project_dir.join("public").join(file), saved.join(file));
    }
}

/// Puts back the build files [`save_build`] kept, where nothing (a build run meanwhile) has
/// taken their place.
fn restore_build(project_dir: &Path) {
    let saved = project_dir.join(SAVED_BUILD);
    for file in BUILD_FILES {
        let target = project_dir.join("public").join(file);
        if saved.join(file).is_file() && !target.exists() {
            let _ = std::fs::copy(saved.join(file), &target);
        }
    }
    let _ = std::fs::remove_dir_all(saved);
}

/// SIGTERM to the whole group `child` leads, then a kill once 3 s have passed. Where there is
/// no `kill` to send it (debian:trixie-slim has none), the kill comes at once.
#[cfg_attr(not(unix), allow(unused_mut))]
pub(crate) async fn stop_group(mut child: tokio::process::Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        let group = format!("-{pid}");
        let sent = std::process::Command::new("kill")
            .args(["-TERM", "--", &group])
            .status();
        if sent.is_ok() {
            let _ = tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
        }
    }
    drop(child);
}

/// Where `bun run build` in `client/` writes the SSR bundle, when the client has `src/ssr.tsx`.
const SSR_BUNDLE: &str = ".blok/build/ssr/ssr.js";

/// The SSR server `serve` runs beside itself: a task that keeps the built bundle running.
#[derive(Debug)]
pub(crate) struct SsrProcess {
    stop: tokio::sync::watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

impl SsrProcess {
    /// Stops the SSR server (SIGTERM to its group) and its restarts.
    pub(crate) async fn stop(self) {
        let _ = self.stop.send(true);
        let _ = self.task.await;
    }
}

/// Starts the built SSR bundle with bun, in a process group of its own, when the client build
/// wrote an SSR URL for it; `None`, with the reason on stderr, otherwise. Refused when something
/// already listens there: pages would render through another app's SSR server, or a stale one a
/// `serve` killed without its shutdown left behind.
pub(crate) fn start_ssr(project_dir: &Path) -> Result<Option<SsrProcess>, BlokError> {
    let url = SsrServer::new(&project_dir.join("public")).url();
    if url.is_empty() || !project_dir.join(SSR_BUNDLE).is_file() {
        return Ok(None);
    }
    if let Some(addr) = listening(&url) {
        return Err(BlokError::invalid_input(
            format!("{addr}, where this app's SSR server listens ({url} in public/.blok-ssr-url), is taken by another process."),
            "cli.serve.ssr",
        )
        .with_remediation(format!(
            "Stop it (`lsof -ti tcp:{} | xargs kill`), or give this app another port: `ssr: {{ host: \"127.0.0.1\", port: 13715 }}` in client/vite.config.ts, then `bun run build`.",
            addr.port()
        )));
    }
    let Some(child) = spawn_ssr(project_dir) else {
        return Ok(None);
    };
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(supervise(child, project_dir.to_path_buf(), stopped));
    Ok(Some(SsrProcess { stop, task }))
}

/// The address of `url` when something accepts connections there.
fn listening(url: &str) -> Option<std::net::SocketAddr> {
    let addrs = reqwest::Url::parse(url).ok()?.socket_addrs(|| None).ok()?;
    addrs
        .into_iter()
        .find(|addr| std::net::TcpStream::connect_timeout(addr, Duration::from_millis(300)).is_ok())
}

fn spawn_ssr(project_dir: &Path) -> Option<tokio::process::Child> {
    let mut bun = tokio::process::Command::new("bun");
    bun.arg(SSR_BUNDLE).current_dir(project_dir);
    // The bundle is the app's code, as a handler is.
    blok_triggers::without_server_secrets(&mut bun);
    spawn_group(&mut bun)
        .map_err(|e| eprintln!("  SSR:     not started; `bun {SSR_BUNDLE}`: {e}"))
        .ok()
}

/// Starts the SSR server again each time it exits, after 1 s, doubling up to 30 s (1 s again
/// after a minute up): a crash costs server rendering only until it is back.
async fn supervise(
    mut child: tokio::process::Child,
    project_dir: PathBuf,
    mut stopped: tokio::sync::watch::Receiver<bool>,
) {
    let mut delay = Duration::from_secs(1);
    loop {
        let up = std::time::Instant::now();
        let exited = tokio::select! {
            _ = stopped.changed() => None,
            status = child.wait() => Some(status),
        };
        let Some(status) = exited else {
            return stop_group(child).await;
        };
        if up.elapsed() > Duration::from_mins(1) {
            delay = Duration::from_secs(1);
        }
        let status = status.map_or_else(|e| e.to_string(), |s| s.to_string());
        eprintln!(
            "[blok] the SSR server stopped ({status}); starting it again in {} s",
            delay.as_secs()
        );
        tokio::select! {
            _ = stopped.changed() => return,
            () = tokio::time::sleep(delay) => {}
        }
        delay = (delay * 2).min(Duration::from_secs(30));
        let Some(next) = spawn_ssr(&project_dir) else {
            return;
        };
        child = next;
    }
}

/// Waits up to 5 s for the SSR server `start_ssr` started to answer, so the server takes traffic
/// (and `/ready` passes) with first visits rendered; until it does, they render in the browser.
pub(crate) async fn wait_ssr(public: &Path) -> bool {
    let ssr = SsrServer::new(public);
    for _ in 0..50 {
        if ssr.answers().await {
            eprintln!("  SSR:     {} (bun {SSR_BUNDLE})", ssr.url());
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    eprintln!(
        "  SSR:     {} gave no answer in 5 s; pages render in the browser until it does",
        ssr.url()
    );
    false
}

/// The client's SSR server, at the URL the BLOK Vite plugin writes in `public/.blok-ssr-url` when
/// the client has an SSR entry (`src/ssr.tsx`): Vite's own `/__inertia_ssr` in dev, Inertia's
/// SSR server (`:13714/render`) after a build. No URL there, no SSR.
#[derive(Debug)]
pub(crate) struct SsrServer {
    url_file: PathBuf,
    http: reqwest::Client,
}

impl SsrServer {
    pub(crate) fn new(public: &Path) -> Self {
        Self {
            url_file: public.join(".blok-ssr-url"),
            http: reqwest::Client::new(),
        }
    }

    /// Read each time: Vite writes it when it starts, and a build rewrites it.
    fn url(&self) -> String {
        let url = std::fs::read_to_string(&self.url_file).unwrap_or_default();
        url.trim().to_owned()
    }

    /// Whether the server answers at all: its `/health`, since `/render` wants a page.
    async fn answers(&self) -> bool {
        let Ok(mut health) = reqwest::Url::parse(&self.url()) else {
            return false;
        };
        health.set_path("/health");
        let sent = self.http.get(health).timeout(Duration::from_secs(1)).send();
        sent.await.is_ok()
    }
}

#[async_trait]
impl PageRenderer for SsrServer {
    async fn render(&self, page: &Value) -> Result<Option<Rendered>, String> {
        let url = self.url();
        if url.is_empty() {
            return Ok(None);
        }
        let sent = self
            .http
            .post(&url)
            .json(page)
            .timeout(Duration::from_secs(2))
            .send();
        let res = sent.await.map_err(|e| format!("{url}: {e}"))?;
        if !res.status().is_success() {
            return Err(format!("{url} answered {}", res.status()));
        }
        res.json::<Rendered>()
            .await
            .map(Some)
            .map_err(|e| format!("{url}: {e}"))
    }
}

/// The Dockerfile stage that builds the client into `/app/public` (and, with an SSR entry, its
/// SSR bundle, with the bun that runs it), and the lines that copy them into the image; nothing
/// for a project without a client. The build decides, so a Dockerfile written before
/// `src/ssr.tsx` existed ships its SSR all the same.
pub(crate) fn docker_stage(client: bool) -> (&'static str, &'static str) {
    if !client {
        return ("", "");
    }
    (
        "# The page app's client (client/), built by the BLOK Vite plugin into public/\n\
         FROM oven/bun:1 AS client\n\
         WORKDIR /app/client\n\
         COPY client/package.json client/bun.lock* ./\n\
         RUN bun install\n\
         COPY client/ ./\n\
         RUN bun run build\n\
         # With src/ssr.tsx the build also wrote .blok/build/ssr/ssr.js, which `serve` runs with bun\n\
         RUN mkdir -p /app/.blok/build/ssr /ssr-bin \\\n\
         \t&& if [ -f /app/.blok/build/ssr/ssr.js ]; then cp \"$(command -v bun)\" /ssr-bin/; fi\n\n",
        "COPY --from=client /app/public/ /app/public/\n\
         COPY --from=client /app/.blok/build/ssr/ /app/.blok/build/ssr/\n\
         COPY --from=client /ssr-bin/ /usr/local/bin/\n",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("blok-spa-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn add_spa_writes_the_client_and_home_page_once() {
        let dir = temp("add");
        std::fs::write(dir.join(".gitignore"), "target/").unwrap();
        std::fs::write(dir.join("blok.json"), r#"{ "name": "shop", "version": "0.1.0", "blok": "3.0.0", "runtimes": { "enabled": {} } }"#).unwrap();
        let out = cmd_add_spa(&dir, false).unwrap();
        let project = crate::project::BlokProjectConfig::load(&dir).unwrap();
        assert_eq!(project.inertia.error_page.as_deref(), Some("Error"));
        assert!(dir.join("client/src/pages/Error.tsx").is_file());
        assert!(out.contains("a home page at /"), "{out}");
        assert!(has_client(&dir));
        let config = std::fs::read_to_string(dir.join("client/vite.config.ts")).unwrap();
        assert!(config.contains("@blokjs/inertia-client/vite") && config.contains("../public"));
        // The SSR build: one file with its packages, which `serve` finds and runs on loopback.
        for line in [
            r#"{ outDir: "../.blok/build/ssr", emptyOutDir: true }"#,
            "ssr: isSsrBuild ? { noExternal: true } : undefined",
            r#"ssr: { host: "127.0.0.1" }"#,
        ] {
            assert!(config.contains(line), "{line}: {config}");
        }
        let package: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(dir.join("client/package.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            package["scripts"]["build"],
            "vite build && bun run build:ssr"
        );
        assert_eq!(
            package["scripts"]["build:ssr"],
            "test ! -f src/ssr.tsx || vite build --ssr src/ssr.tsx"
        );
        let home: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(dir.join("workflows/v1/home/home.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(home["response"]["page"], "Home");
        let ignore = std::fs::read_to_string(dir.join(".gitignore")).unwrap();
        assert!(
            ignore.starts_with("target/\nclient/node_modules/\n"),
            "{ignore}"
        );
        let err = cmd_add_spa(&dir, false).unwrap_err();
        assert!(
            err.message.contains("client/package.json already exists"),
            "{err}"
        );
        let again = cmd_add_spa(&dir, true).unwrap();
        assert!(again.contains("no home page"), "{again}");
        let ignore = std::fs::read_to_string(dir.join(".gitignore")).unwrap();
        assert_eq!(ignore.matches("public/assets/").count(), 1, "{ignore}");
    }

    /// Inertia's SSR protocol against a real server: the page goes as JSON, `{ head, body }` back.
    #[tokio::test]
    async fn the_ssr_server_renders_the_page_at_the_url_vite_wrote() {
        use axum::{Json, Router, http::StatusCode, routing::post};
        let app = Router::new()
            .route(
                "/render",
                post(|Json(page): Json<Value>| async move {
                    let body = format!("<div id=\"app\">{}</div>", page["props"]["greeting"]);
                    Json(serde_json::json!({ "head": ["<title>Home</title>"], "body": body }))
                }),
            )
            .route(
                "/broken",
                post(|| async { StatusCode::INTERNAL_SERVER_ERROR }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        let dir = temp("ssr");
        let ssr = SsrServer::new(&dir);
        let page = serde_json::json!({ "component": "Home", "props": { "greeting": "Oi" } });
        assert_eq!(ssr.render(&page).await, Ok(None), "no URL file, no SSR");
        std::fs::write(dir.join(".blok-ssr-url"), format!("http://{addr}/render\n")).unwrap();
        let rendered = ssr.render(&page).await.unwrap().unwrap();
        assert_eq!(rendered.head, ["<title>Home</title>"]);
        assert_eq!(rendered.body, "<div id=\"app\">\"Oi\"</div>");
        std::fs::write(dir.join(".blok-ssr-url"), format!("http://{addr}/broken")).unwrap();
        let err = ssr.render(&page).await.unwrap_err();
        assert!(err.contains("500"), "{err}");
    }

    /// Inertia's SSR server in miniature: it listens where `.blok-ssr-url` says, like the real one,
    /// renders with its pid, and `/crash` ends it.
    const FAKE_SSR: &str = r#"
const url = new URL((await Bun.file("public/.blok-ssr-url").text()).trim());
Bun.serve({
  hostname: url.hostname,
  port: Number(url.port),
  fetch: async (req) => {
    const path = new URL(req.url).pathname;
    if (path === "/crash") process.exit(1);
    if (path === "/health") return Response.json({ status: "OK" });
    return Response.json({ head: [], body: `<div data-server-rendered="true">${process.pid}</div>` });
  },
});
"#;

    /// A project with the fake SSR bundle built, its URL on a free port.
    fn ssr_project(name: &str) -> (std::path::PathBuf, std::net::SocketAddr) {
        let dir = temp(name);
        std::fs::create_dir_all(dir.join("public")).unwrap();
        std::fs::create_dir_all(dir.join(".blok/build/ssr")).unwrap();
        std::fs::write(dir.join(SSR_BUNDLE), FAKE_SSR).unwrap();
        let addr = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let url = format!("http://{addr}/render\n");
        std::fs::write(dir.join("public/.blok-ssr-url"), url).unwrap();
        (dir, addr)
    }

    /// The pid of the SSR server that rendered a page.
    async fn rendered_by(public: &Path) -> String {
        let page = serde_json::json!({ "component": "Home", "props": {} });
        let rendered = SsrServer::new(public).render(&page).await.unwrap().unwrap();
        let body = rendered.body;
        body.trim_start_matches("<div data-server-rendered=\"true\">")
            .trim_end_matches("</div>")
            .to_owned()
    }

    /// `serve` runs the built SSR bundle with bun, takes traffic once it answers, starts it again
    /// when it exits, and stops it.
    #[cfg(unix)]
    #[tokio::test]
    async fn serve_runs_the_built_ssr_bundle_again_after_a_crash_until_it_stops() {
        let (dir, addr) = ssr_project("ssr-bundle");
        let public = dir.join("public");
        let url = std::fs::read_to_string(public.join(".blok-ssr-url")).unwrap();
        std::fs::write(public.join(".blok-ssr-url"), "").unwrap();
        assert!(
            start_ssr(&dir).unwrap().is_none(),
            "the build wrote no SSR URL: no SSR"
        );
        std::fs::write(public.join(".blok-ssr-url"), url).unwrap();
        let ssr = start_ssr(&dir).unwrap().unwrap();
        assert!(wait_ssr(&public).await);
        let first = rendered_by(&public).await;
        let _ = reqwest::get(format!("http://{addr}/crash")).await;
        assert!(
            wait_ssr(&public).await,
            "the SSR server was not started again"
        );
        let second = rendered_by(&public).await;
        assert!(alive(&second) && second != first, "{first} then {second}");
        ssr.stop().await;
        assert!(!outlives(&second).await, "the SSR server outlived serve");
        assert!(std::net::TcpStream::connect(addr).is_err());
    }

    /// Another process on the SSR server's port would render this app's pages: `serve` refuses.
    #[tokio::test]
    async fn serve_refuses_an_ssr_port_another_process_holds() {
        let (dir, addr) = ssr_project("ssr-taken");
        let _other = std::net::TcpListener::bind(addr).unwrap();
        let err = start_ssr(&dir).unwrap_err();
        assert!(
            err.message
                .contains(&format!("{addr}, where this app's SSR server listens")),
            "{err}"
        );
        let hint = err.extra.and_then(|e| e.remediation).unwrap_or_default();
        assert!(
            hint.contains(&format!("lsof -ti tcp:{}", addr.port())),
            "{hint}"
        );
    }

    /// Whether `pid` runs: a zombie (killed, not yet reaped by PID 1, which on Linux CI happens a
    /// moment later) does not, though `kill -0` still finds it.
    fn alive(pid: &str) -> bool {
        std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", pid])
            .output()
            .is_ok_and(|out| {
                let stat = String::from_utf8_lossy(&out.stdout);
                !stat.trim().is_empty() && !stat.trim().starts_with('Z')
            })
    }

    /// Whether `pid` still runs 2 s after `stop_dev` returned.
    async fn outlives(pid: &str) -> bool {
        for _ in 0..100 {
            if !alive(pid) {
                return false;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        true
    }

    /// `serve` after `dev` finds the build again: `dev` kept its descriptor and SSR URL.
    #[tokio::test]
    async fn the_build_comes_back_after_dev() {
        let dir = temp("restore");
        std::fs::create_dir_all(dir.join("public")).unwrap();
        let descriptor = dir.join("public/.blok-vite.json");
        let ssr_url = dir.join("public/.blok-ssr-url");
        std::fs::write(&descriptor, "{\n  \"mode\": \"build\"\n}").unwrap();
        std::fs::write(&ssr_url, "http://127.0.0.1:13714/render").unwrap();
        save_build(&dir);
        // Vite's dev server writes over both.
        std::fs::write(&descriptor, "{\n  \"mode\": \"dev\"\n}").unwrap();
        std::fs::write(&ssr_url, "http://localhost:5173/__inertia_ssr").unwrap();
        let child = spawn_group(&mut tokio::process::Command::new("true")).unwrap();
        stop_dev(Some(child), &dir).await;
        assert!(
            std::fs::read_to_string(&descriptor)
                .unwrap()
                .contains("build")
        );
        assert_eq!(
            std::fs::read_to_string(&ssr_url).unwrap(),
            "http://127.0.0.1:13714/render"
        );
        assert!(!dir.join(SAVED_BUILD).exists());
    }

    /// `bun run dev` is a parent of Vite: stopping it stops Vite too, and no dev descriptor stays.
    #[cfg(unix)]
    #[tokio::test]
    async fn stopping_the_client_stops_its_children_and_leaves_no_dev_descriptor() {
        let dir = temp("stop");
        std::fs::create_dir_all(dir.join("public")).unwrap();
        let descriptor = dir.join("public/.blok-vite.json");
        std::fs::write(&descriptor, "{\n  \"mode\": \"dev\"\n}").unwrap();
        let ssr_url = dir.join("public/.blok-ssr-url");
        std::fs::write(&ssr_url, "http://localhost:5173/__inertia_ssr").unwrap();
        stop_dev(None, &dir).await;
        assert!(descriptor.exists(), "no client was started");
        let pidfile = dir.join("vite.pid");
        let script = format!("sleep 30 & echo $! > {}; wait", pidfile.display());
        let child = spawn_group(tokio::process::Command::new("sh").args(["-c", &script])).unwrap();
        let mut grandchild = String::new();
        for _ in 0..50 {
            grandchild = std::fs::read_to_string(&pidfile)
                .unwrap_or_default()
                .trim()
                .to_owned();
            if !grandchild.is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(alive(&grandchild), "{grandchild}");
        stop_dev(Some(child), &dir).await;
        assert!(
            !outlives(&grandchild).await,
            "the child's own child outlived it"
        );
        assert!(!descriptor.exists());
        assert!(!ssr_url.exists(), "the dev SSR URL went with Vite");
        std::fs::write(&descriptor, "{\n  \"mode\": \"build\"\n}").unwrap();
        let child = spawn_group(&mut tokio::process::Command::new("true")).unwrap();
        stop_dev(Some(child), &dir).await;
        assert!(descriptor.exists(), "a build's descriptor stays");
    }
}
