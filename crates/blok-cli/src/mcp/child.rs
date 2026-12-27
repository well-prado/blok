//! Runs `blokctl` in a draft, in a process of its own: what it prints never reaches the protocol, a
//! run that hangs is killed, and it knows no token, database or connection of the person's
//! environment (a workflow and a node can read theirs, and an agent reads what they answer).

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use blok_domain::BlokError;
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;

use crate::commands::contained;
use crate::draft::refused;
use crate::project::cli_io;

/// What finds the languages, their caches and the network's proxy. Everything else stays out.
const KEPT: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "TZ",
    "TMPDIR",
    "TEMP",
    "TMP",
    "USERPROFILE",
    "LOCALAPPDATA",
    "APPDATA",
    "SYSTEMROOT",
    "SYSTEMDRIVE",
    "WINDIR",
    "COMSPEC",
    "PATHEXT",
    "PROGRAMFILES",
    "PROGRAMDATA",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "ALL_PROXY",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NODE_EXTRA_CA_CERTS",
    "GIT_SSL_CAINFO",
    "JAVA_HOME",
    "GOPATH",
    "GOROOT",
    "GOCACHE",
    "GOMODCACHE",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "DOTNET_ROOT",
    "BUN_INSTALL",
    "GEM_HOME",
    "MIX_HOME",
    "HEX_HOME",
    "PUB_CACHE",
    "ANDROID_HOME",
    "BLOK_CATALOG",
];

fn kept(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    KEPT.contains(&name.as_str()) || name.starts_with("LC_") || name.starts_with("XDG_")
}

/// What a command said and whether it succeeded.
pub(crate) struct Said {
    pub(crate) ok: bool,
    pub(crate) out: String,
    pub(crate) err: String,
}

impl Said {
    /// Both streams, as a person would have read them.
    pub(crate) fn all(&self) -> String {
        [self.out.trim_end(), self.err.trim_end()]
            .into_iter()
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

pub(crate) async fn blokctl(
    exe: &Path,
    dir: &Path,
    args: &[&str],
    input: &str,
    limit: Duration,
) -> Result<Said, BlokError> {
    run(exe, dir, args, input, limit).await
}

/// Installs the packages a connector brought, without running their install scripts.
pub(crate) async fn install_packages(dir: &Path) -> Result<Said, BlokError> {
    let args = ["install", "--ignore-scripts"];
    run(
        &PathBuf::from("bun"),
        dir,
        &args,
        "",
        Duration::from_mins(3),
    )
    .await
}

async fn run(
    program: &Path,
    dir: &Path,
    args: &[&str],
    input: &str,
    limit: Duration,
) -> Result<Said, BlokError> {
    let mut child = Command::new(program)
        .args(args)
        .current_dir(dir)
        .env_clear()
        .envs(std::env::vars_os().filter(|(name, _)| name.to_str().is_some_and(kept)))
        .env(contained::ENV, contained::FAKE)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("NO_COLOR", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| cli_io(&format!("start {}", program.display()), &e))?;
    if let Some(mut stdin) = child.stdin.take() {
        // One that ended before it read it all says why in its own output.
        let _ = stdin.write_all(input.as_bytes()).await;
    }
    let ended = tokio::time::timeout(limit, child.wait_with_output()).await;
    let out = ended
        .map_err(|_| {
            let what = args.join(" ");
            refused(
                "timeout",
                format!(
                    "`{what}` did not end within {} s, and was stopped.",
                    limit.as_secs()
                ),
            )
        })?
        .map_err(|e| cli_io("run blokctl", &e))?;
    Ok(Said {
        ok: out.status.success(),
        out: String::from_utf8_lossy(&out.stdout).into_owned(),
        err: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::kept;

    #[test]
    fn no_secret_of_the_environment_goes_along() {
        for name in ["PATH", "HOME", "LC_ALL", "https_proxy", "XDG_CACHE_HOME"] {
            assert!(kept(name), "{name}");
        }
        for name in [
            "BLOK_STUDIO_TOKEN",
            "DATABASE_URL",
            "BLOK_SECRETS_KEY",
            "BLOK_JWT_SECRET",
            "GITHUB_TOKEN",
            "AWS_SECRET_ACCESS_KEY",
            "BLOK_CONNECTIONS_JSON",
            "BLOK_CLOUD_TOKEN",
            "SSH_AUTH_SOCK",
        ] {
            assert!(!kept(name), "{name}");
        }
    }
}
