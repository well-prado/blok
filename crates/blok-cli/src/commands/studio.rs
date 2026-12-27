//! `blokctl studio`: opens the project's Studio in the browser with one command (BLOK-459). It
//! joins the `blokctl dev` that already runs in the folder, or starts one on a free port and stops
//! it with Ctrl-C.

use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use blok_domain::{BlokError, ErrorCategory};
use blok_engine::HostBinaryProbe;
use blok_server::studio_api::files::ProjectFiles as _;
use blok_server::studio_api::screens::{Packed, Screens};
use serde_json::Value;

use super::dev::DevOptions;
use super::studio_files::{Files, instance_of, kept_key};
use crate::project::BlokProjectConfig;

/// The first port `blokctl studio` tries, the one `blokctl dev` uses.
const FIRST_PORT: u16 = 3000;
const PORTS_TRIED: u16 = 100;

static PACKED: Packed = include!(concat!(env!("OUT_DIR"), "/studio_screens.rs"));

/// Studio's pages: a build in a folder when one was asked for, else the ones in this binary.
pub(crate) fn screens(asked: Option<&Path>) -> Screens {
    asked.map_or(Screens::Packed(PACKED), |dir| {
        Screens::Folder(dir.to_path_buf())
    })
}

/// The Studio of a `dev` that is about to listen.
pub(crate) struct Door {
    pub files: Arc<Files>,
    /// Open it in the browser.
    pub open: bool,
}

impl Door {
    /// Now that the app listens at `base`: says so in the project's folder, opens the browser when
    /// asked to, and returns the link.
    pub(crate) fn opened(&self, base: &str) -> Result<String, BlokError> {
        self.files.listens_at(base)?;
        if self.open {
            browse(&format!("{base}/__blok/open/{}", self.files.ticket()?));
        }
        Ok(link(base, self.files.key()))
    }
}

/// The page with the key in the part of an address that is never sent to a server.
fn link(base: &str, key: &str) -> String {
    format!("{base}/__blok/studio#key={key}")
}

/// The address a browser on this machine uses for `host`.
pub(crate) fn browser_base(host: &str, port: u16) -> String {
    match host {
        "0.0.0.0" | "::" | "[::]" => format!("http://127.0.0.1:{port}"),
        host => format!("http://{host}:{port}"),
    }
}

/// What `blokctl studio` was asked for. A `dev` that already runs keeps its own port, database
/// and workers.
#[derive(Debug, clap::Args)]
pub struct StudioStart {
    /// The port to start on (default: the first free one from 3000).
    #[arg(long)]
    pub port: Option<u16>,
    /// PostgreSQL or SQLite URL of the app it starts (defaults to `.blok/dev.sqlite`).
    #[arg(long)]
    pub db: Option<String>,
    /// The app it starts also runs queued jobs, crons and durable retries, as `dev --workers`.
    #[arg(long)]
    pub workers: bool,
    /// Only print the link.
    #[arg(long)]
    pub no_open: bool,
}

/// `blokctl studio [--port <n>] [--db <url>] [--workers] [--no-open]`.
pub async fn cmd_studio(
    project_dir: &Path,
    start: StudioStart,
    probe: &dyn HostBinaryProbe,
) -> Result<String, BlokError> {
    if !project_dir.join("blok.json").is_file() {
        return Err(no_project(project_dir));
    }
    BlokProjectConfig::load(project_dir)?;
    if let Some(found) = join(project_dir, !start.no_open).await {
        return Ok(found);
    }
    let port = start.port.map_or_else(free_port, Ok)?;
    eprintln!("blok: starting the app and its Studio. Ctrl-C stops both.");
    let opts = DevOptions {
        host: "127.0.0.1".to_owned(),
        port,
        db: start.db,
        memory: false,
        studio_dir: None,
        vm: false,
        workers: start.workers,
        open: !start.no_open,
    };
    super::services::dev_project(project_dir, &opts, probe).await
}

fn no_project(dir: &Path) -> BlokError {
    let why = format!(
        "Studio opens a BLOK project, and {} has no blok.json.",
        dir.display()
    );
    // The way this command was called: from npm there may be no `blokctl` on the PATH.
    let blokctl = if std::env::var_os("BLOKCTL_NPM").is_some() {
        "npx blokctl@next"
    } else {
        "blokctl"
    };
    let how = format!(
        "Go to your project's folder, or make one: `{blokctl} init my-app`, then `cd my-app` and \
        `{blokctl} studio`. `{blokctl} blueprints list` shows whole systems to start from."
    );
    BlokError::new(
        "project_config_missing",
        why,
        "cli.studio",
        ErrorCategory::Configuration,
    )
    .with_remediation(how)
}

/// The first port nobody listens on, else one the system picks.
fn free_port() -> Result<u16, BlokError> {
    let free = |port: u16| std::net::TcpListener::bind(("127.0.0.1", port)).ok();
    let found = (FIRST_PORT..FIRST_PORT + PORTS_TRIED).find_map(free);
    let listener = found.or_else(|| free(0));
    listener
        .and_then(|l| l.local_addr().ok())
        .map(|addr| addr.port())
        .ok_or_else(|| BlokError::unexpected("No free port on 127.0.0.1.", "cli.studio"))
}

/// Opens the Studio of the `blokctl dev` that runs in this folder, or in one of its services.
async fn join(project_dir: &Path, open: bool) -> Option<String> {
    let services = super::services::local_services(project_dir);
    let own = std::iter::once(project_dir.to_path_buf());
    for dir in own.chain(services.into_iter().map(|service| service.dir)) {
        if let Some((base, key)) = running(&dir).await {
            if open {
                match ticket(&base, &key).await {
                    Some(ticket) => browse(&format!("{base}/__blok/open/{ticket}")),
                    None => continue,
                }
            }
            return Some(format!(
                "blokctl dev already runs here. Its Studio: {}\n",
                link(&base, &key)
            ));
        }
    }
    None
}

fn client() -> Option<reqwest::Client> {
    let quick = Duration::from_secs(2);
    let client = reqwest::Client::builder().no_proxy().timeout(quick);
    // Windows tries a closed port of its own again for 2 s; one that listens here answers at once.
    let client = client.connect_timeout(Duration::from_millis(300));
    client.build().ok()
}

/// Where this folder's `dev` answers, and its key. The file it left may be of one that ended, and
/// its port another program's by now, so whoever answers has to name the key first.
async fn running(dir: &Path) -> Option<(String, String)> {
    let kept = kept_key(dir)?;
    let base = kept.url?;
    let asked = client()?.get(format!("{base}/__blok/api/v1")).send().await;
    let about: Value = asked.ok()?.json().await.ok()?;
    (about["instance"] == instance_of(&kept.key).as_str()).then_some((base, kept.key))
}

async fn ticket(base: &str, key: &str) -> Option<String> {
    let asked = client()?.post(format!("{base}/__blok/open"));
    let answer = asked.header("x-blok-studio-key", key).send().await.ok()?;
    let answer: Value = answer.json().await.ok()?;
    answer["ticket"].as_str().map(str::to_owned)
}

/// Opens `url` in the person's browser, when this machine has one to show.
fn browse(url: &str) {
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let Some((program, before)) = opener(std::env::consts::OS, &var) else {
        return;
    };
    let mut command = std::process::Command::new(&program);
    command.args(before).arg(url);
    let quiet = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let Ok(mut child) = quiet.spawn() else {
        eprintln!("blok: no browser opened; open the link yourself.");
        return;
    };
    // Waited for, so it does not stay behind as a zombie.
    std::thread::spawn(move || child.wait());
}

/// What opens an address here; `None` where nobody would see it (`BROWSER=none`, over SSH, or
/// Linux without a desktop).
fn opener(
    os: &str,
    var: &dyn Fn(&str) -> Option<String>,
) -> Option<(String, &'static [&'static str])> {
    if let Some(browser) = var("BROWSER") {
        return (browser != "none").then_some((browser, &[]));
    }
    if var("SSH_CONNECTION").is_some() {
        return None;
    }
    match os {
        "macos" => Some(("open".to_owned(), &[])),
        "windows" => Some(("rundll32".to_owned(), &["url.dll,FileProtocolHandler"])),
        _ if var("WSL_DISTRO_NAME").is_some() => {
            let args = &["url.dll,FileProtocolHandler"];
            Some(("rundll32.exe".to_owned(), args))
        }
        _ if var("DISPLAY").or_else(|| var("WAYLAND_DISPLAY")).is_some() => {
            Some(("xdg-open".to_owned(), &[]))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_browser_opens_only_where_somebody_sees_it() {
        let with = |os: &str, set: &[(&str, &str)]| {
            let var = |name: &str| {
                let found = set.iter().find(|(n, _)| *n == name);
                found.map(|(_, value)| (*value).to_owned())
            };
            opener(os, &var).map(|(program, _)| program)
        };
        assert_eq!(with("macos", &[]).as_deref(), Some("open"));
        assert_eq!(with("windows", &[]).as_deref(), Some("rundll32"));
        assert_eq!(with("linux", &[]), None);
        assert_eq!(
            with("linux", &[("DISPLAY", ":0")]).as_deref(),
            Some("xdg-open")
        );
        let wsl = with("linux", &[("WSL_DISTRO_NAME", "Ubuntu")]);
        assert_eq!(wsl.as_deref(), Some("rundll32.exe"));
        assert_eq!(with("macos", &[("SSH_CONNECTION", "1.2.3.4 1 2 3")]), None);
        assert_eq!(with("macos", &[("BROWSER", "none")]), None);
        let chosen = with("linux", &[("BROWSER", "firefox")]);
        assert_eq!(chosen.as_deref(), Some("firefox"));
    }

    #[test]
    fn a_link_names_an_address_a_browser_can_reach() {
        assert_eq!(browser_base("0.0.0.0", 3000), "http://127.0.0.1:3000");
        assert_eq!(browser_base("127.0.0.1", 3001), "http://127.0.0.1:3001");
    }
}
