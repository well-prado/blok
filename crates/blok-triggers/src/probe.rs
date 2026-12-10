//! Real host-machine binary probe implementing `blok_engine::HostBinaryProbe` (DIP).
//!
//! Invokes only the minimal version flag of a language binary (e.g. `python3 --version`,
//! `go version`, `node --version`) and combines stdout + stderr so runtimes like Java work too.

use std::process::Command;

use blok_domain::HostOs;
use blok_engine::HostBinaryProbe;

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
        let output = Command::new(binary).args(args).output().ok()?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let combined = format!("{stdout}\n{stderr}").trim().to_owned();
        if output.status.success() || !combined.is_empty() {
            Some(combined)
        } else {
            None
        }
    }
}
