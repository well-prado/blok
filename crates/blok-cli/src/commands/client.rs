//! A page app's client: `client/`, a Vite project with the BLOK Inertia plugin
//! (`@blokjs/inertia-client/vite`) that builds into `public/`. `blokctl add spa` writes it,
//! `blokctl dev` runs its Vite beside the server, and the `deploy init` Dockerfile builds it in a
//! stage of its own.

use std::path::Path;
use std::process::Stdio;

use blok_domain::BlokError;

use crate::project::cli_io;

const PACKAGE_JSON: &str = r#"{
  "name": "client",
  "private": true,
  "type": "module",
  "scripts": {
    "dev": "vite",
    "build": "vite build"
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
export default defineConfig({
  plugins: [react(), ...blokInertia({ pages: { path: "src/pages", extension: [".tsx"] } })],
  build: { outDir: "../public", emptyOutDir: false },
});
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
import { createRoot } from "react-dom/client";

// No `resolve`: the BLOK Vite plugin (through @inertiajs/vite) finds src/pages/**/*.tsx.
void createInertiaApp({
  setup({ el, App, props }) {
    if (el) createRoot(el).render(<App {...props} />);
  },
});
"#;

const HOME_TSX: &str = r#"// The props are what workflows/v1/home/home.json returns (`BlokPages["Home"]`, .blok/pages.d.ts).
export default function Home({ greeting }: BlokPages["Home"]) {
  return (
    <main>
      <h1>{greeting}</h1>
    </main>
  );
}
"#;

const HOME_WORKFLOW: &str = r#"{
  "$schema": "../../../.blok/project-workflow.schema.json",
  "name": "home",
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
    ignore_build_output(project_dir)?;
    let home_line = if with_home {
        "a home page at / (workflows/v1/home/home.json)"
    } else {
        "no home page (workflows/v1/home/home.json was already there)"
    };
    Ok(format!(
        "Added the page app client in client/ (React, Vite and the BLOK Inertia plugin) and {home_line}.\nNext: `bun install` in client/, then `blokctl dev` runs its Vite too; `bun run build` there writes public/ for `blokctl serve`.\n"
    ))
}

fn ignore_build_output(project_dir: &Path) -> Result<(), BlokError> {
    let path = project_dir.join(".gitignore");
    let mut text = std::fs::read_to_string(&path).unwrap_or_default();
    for line in IGNORED {
        if !text.lines().any(|l| l.trim() == line) {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(line);
            text.push('\n');
        }
    }
    std::fs::write(&path, text).map_err(|e| cli_io("write .gitignore", &e))
}

/// Starts `bun run dev` in `client/`, its proxy pointed at the server on `port`; `None`, with the
/// reason on stderr, when there is no client, its packages are not installed or bun is missing.
pub(crate) fn start_dev(project_dir: &Path, port: u16) -> Option<tokio::process::Child> {
    if !has_client(project_dir) {
        return None;
    }
    let dir = project_dir.join("client");
    if !dir.join("node_modules").is_dir() {
        eprintln!("  Client:  not started; run `bun install` in client/ first");
        return None;
    }
    let mut bun = tokio::process::Command::new("bun");
    bun.args(["run", "dev"])
        .current_dir(&dir)
        .env("BLOK_URL", format!("http://127.0.0.1:{port}"));
    match spawn_group(&mut bun) {
        Ok(child) => {
            eprintln!(
                "  Client:  Vite (bun run dev in client/), hot reload through this server's pages"
            );
            Some(child)
        }
        Err(e) => {
            eprintln!("  Client:  not started; `bun run dev` in client/: {e}");
            None
        }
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
    let Some(mut child) = child else { return };
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        let group = format!("-{pid}");
        let _ = std::process::Command::new("kill")
            .args(["-TERM", "--", &group])
            .status();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(3), child.wait()).await;
    }
    drop(child);
    let descriptor = project_dir.join("public/.blok-vite.json");
    let dev = std::fs::read_to_string(&descriptor).is_ok_and(|t| t.contains("\"mode\": \"dev\""));
    if dev {
        let _ = std::fs::remove_file(descriptor);
    }
}

/// The Dockerfile stage that builds the client into `/app/public`, and the line that copies it
/// into the image; nothing for a project without one.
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
         RUN bun run build\n\n",
        "COPY --from=client /app/public/ /app/public/\n",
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
        let out = cmd_add_spa(&dir, false).unwrap();
        assert!(out.contains("a home page at /"), "{out}");
        assert!(has_client(&dir));
        let config = std::fs::read_to_string(dir.join("client/vite.config.ts")).unwrap();
        assert!(config.contains("@blokjs/inertia-client/vite") && config.contains("../public"));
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

    fn alive(pid: &str) -> bool {
        std::process::Command::new("kill")
            .args(["-0", pid])
            .status()
            .is_ok_and(|s| s.success())
    }

    /// `bun run dev` is a parent of Vite: stopping it stops Vite too, and no dev descriptor stays.
    #[cfg(unix)]
    #[tokio::test]
    async fn stopping_the_client_stops_its_children_and_leaves_no_dev_descriptor() {
        let dir = temp("stop");
        std::fs::create_dir_all(dir.join("public")).unwrap();
        let descriptor = dir.join("public/.blok-vite.json");
        std::fs::write(&descriptor, "{\n  \"mode\": \"dev\"\n}").unwrap();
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
        assert!(!alive(&grandchild), "the child's own child outlived it");
        assert!(!descriptor.exists());
        std::fs::write(&descriptor, "{\n  \"mode\": \"build\"\n}").unwrap();
        let child = spawn_group(&mut tokio::process::Command::new("true")).unwrap();
        stop_dev(Some(child), &dir).await;
        assert!(descriptor.exists(), "a build's descriptor stays");
    }
}
