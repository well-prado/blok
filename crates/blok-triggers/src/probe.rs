//! Real host-machine binary probe implementing `blok_engine::HostBinaryProbe` (DIP).
//!
//! Invokes only the minimal version flag of a language binary (e.g. `python3 --version`,
//! `go version`, `node --version`) and combines stdout + stderr so runtimes like Java work too.

use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;

use blok_domain::HostOs;
use blok_engine::HostBinaryProbe;
use serde_json::{Map, Value};

/// Probes installed language toolchains on the local computer for `RuntimeManager` and `blokctl`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemBinaryProbe;

impl SystemBinaryProbe {
    pub const fn new() -> Self {
        Self
    }

    pub const fn current_os() -> HostOs {
        if cfg!(target_os = "macos") {
            HostOs::MacOs
        } else if cfg!(target_os = "windows") {
            HostOs::Windows
        } else {
            HostOs::Linux
        }
    }
}

impl HostBinaryProbe for SystemBinaryProbe {
    fn host_os(&self) -> HostOs {
        Self::current_os()
    }

    fn probe_version_output(&self, binary: &str, args: &[String]) -> Option<String> {
        // Probe the same binary the workers will launch, so an override is checked, not PATH.
        let binary = tool_binary(binary);
        let key = cache_key(&binary, args);
        if let Some(hit) = key.as_deref().and_then(cached) {
            return Some(hit);
        }
        let output = Command::new(&binary).args(args).output().ok()?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let combined = format!("{stdout}\n{stderr}").trim().to_owned();
        if output.status.success()
            && let Some(key) = key
        {
            remember(key, &combined);
        }
        if output.status.success() || !combined.is_empty() {
            Some(combined)
        } else {
            None
        }
    }
}

static ROUTED_TOOLS: OnceLock<PathBuf> = OnceLock::new();

/// Runs every toolchain program that has a file of its name in `dir` from there, ahead of
/// `BLOK_<NAME>_BIN` and `PATH`: `blokctl dev --vm` puts there one script per compiler that runs
/// it in the VM of its build image (ADR 0026). Set once per process; a later call is ignored.
pub fn route_tools(dir: PathBuf) {
    let _ = ROUTED_TOOLS.set(dir);
}

/// The toolchain binary to run for `name` (`ruby`, `javac`, `node`, ...): its script in the
/// [`route_tools`] folder, else the value of `BLOK_<NAME>_BIN` when set and not blank, otherwise
/// `name` itself, looked up on `PATH`. Readiness checks, `blokctl doctor` and the workers all
/// resolve binaries through here.
pub fn tool_binary(name: &str) -> String {
    let routed = ROUTED_TOOLS.get().map(|dir| dir.join(name));
    if let Some(path) = routed.filter(|path| path.is_file()) {
        return path.display().to_string();
    }
    let binary = tool_binary_with(name, |key| std::env::var(key).ok());
    if cfg!(windows) && !binary.contains(['/', '\\', '.']) {
        let dirs = std::env::var_os("PATH").unwrap_or_default();
        return windows_program(&binary, std::env::split_paths(&dirs));
    }
    binary
}

/// Windows starts `x.exe` for a bare `x`, but never the `x.bat` or `x.cmd` that `kotlinc`, `mix`,
/// `composer` and `az` ship as, so those are started by their full path.
fn windows_program(name: &str, mut dirs: impl Iterator<Item = PathBuf>) -> String {
    dirs.find_map(|dir| {
        ["exe", "cmd", "bat"]
            .iter()
            .map(|ext| dir.join(format!("{name}.{ext}")))
            .find(|file| file.is_file())
    })
    .map_or_else(|| name.to_owned(), |file| file.display().to_string())
}

fn tool_binary_with(name: &str, lookup: impl Fn(&str) -> Option<String>) -> String {
    let key = format!("BLOK_{}_BIN", name.to_ascii_uppercase());
    lookup(&key)
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| name.to_owned())
}

/// Probe results are cached across invocations (some toolchains, like `kotlinc`, take over a
/// second just to print their version). The key is the resolved binary, its size and mtime, and
/// the arguments, so installing or upgrading a toolchain invalidates its entry.
fn cache_key(binary: &str, args: &[String]) -> Option<String> {
    let path = resolve_binary(binary)?;
    let meta = std::fs::metadata(&path).ok()?;
    let mtime = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some(format!(
        "{}|{}|{mtime}|{}",
        path.display(),
        meta.len(),
        args.join(" ")
    ))
}

fn resolve_binary(binary: &str) -> Option<PathBuf> {
    let found = if binary.contains(std::path::MAIN_SEPARATOR) {
        Some(PathBuf::from(binary))
    } else {
        std::env::var_os("PATH").and_then(|paths| {
            std::env::split_paths(&paths)
                .map(|dir| dir.join(binary))
                .find(|candidate| candidate.is_file())
        })
    }?;
    std::fs::canonicalize(found).ok()
}

fn cache_file() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))?;
    Some(base.join("blok").join("binary-probes.json"))
}

fn load_cache() -> Map<String, Value> {
    cache_file()
        .and_then(|file| std::fs::read_to_string(file).ok())
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|value| match value {
            Value::Object(map) => Some(map),
            _ => None,
        })
        .unwrap_or_default()
}

fn cached(key: &str) -> Option<String> {
    load_cache().get(key)?.as_str().map(str::to_owned)
}

fn remember(key: String, output: &str) {
    let Some(file) = cache_file() else {
        return;
    };
    let mut map = load_cache();
    map.insert(key, Value::String(output.to_owned()));
    if let (Some(dir), Ok(raw)) = (file.parent(), serde_json::to_string(&map)) {
        let _ = std::fs::create_dir_all(dir);
        let _ = std::fs::write(&file, raw);
    }
}

#[cfg(test)]
mod tests {
    use super::{route_tools, tool_binary, tool_binary_with, windows_program};

    #[test]
    fn windows_finds_the_batch_file_a_tool_ships_as() {
        let dir = std::env::temp_dir().join(format!("blok-win-tools-{}", std::process::id()));
        let (first, second) = (dir.join("a"), dir.join("b"));
        for folder in [&first, &second] {
            std::fs::create_dir_all(folder).unwrap();
        }
        std::fs::write(second.join("kotlinc"), "").unwrap();
        std::fs::write(second.join("kotlinc.bat"), "").unwrap();
        let find = |name: &str| windows_program(name, [first.clone(), second.clone()].into_iter());
        assert_eq!(
            find("kotlinc"),
            second.join("kotlinc.bat").display().to_string()
        );
        assert_eq!(find("swift"), "swift");
        std::fs::write(first.join("kotlinc.exe"), "").unwrap();
        assert_eq!(
            find("kotlinc"),
            first.join("kotlinc.exe").display().to_string()
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn tool_binary_honors_override_and_ignores_blank() {
        let env = |key: &str| match key {
            "BLOK_RUBY_BIN" => Some("/opt/homebrew/opt/ruby/bin/ruby".to_owned()),
            "BLOK_PHP_BIN" => Some("  ".to_owned()),
            _ => None,
        };
        assert_eq!(
            tool_binary_with("ruby", env),
            "/opt/homebrew/opt/ruby/bin/ruby"
        );
        assert_eq!(tool_binary_with("php", env), "php");
        assert_eq!(tool_binary_with("python3", env), "python3");
    }

    #[test]
    fn a_routed_tool_runs_from_its_folder_and_the_others_as_before() {
        let dir = std::env::temp_dir().join(format!("blok-routed-tools-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("blok-test-compiler"), "#!/bin/sh\n").unwrap();
        route_tools(dir.clone());
        assert_eq!(
            tool_binary("blok-test-compiler"),
            dir.join("blok-test-compiler").display().to_string()
        );
        assert_eq!(tool_binary("blok-test-other"), "blok-test-other");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
