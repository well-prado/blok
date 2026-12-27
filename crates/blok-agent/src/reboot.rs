//! The host's own reboot (CLOUD-602): whether a new kernel waits for one, and doing it when the config
//! names the boot this machine is in, so a config read again after it never reboots twice.

use std::path::{Path, PathBuf};

use blok_cloud_core::types::{BootStatus, HostConfig};

use crate::{AgentError, Result, note};

/// The machine the agent runs on.
#[derive(Debug, Clone)]
pub struct Machine {
    root: PathBuf,
    reboot: Vec<String>,
}

impl Default for Machine {
    fn default() -> Self {
        Self::new("/", ["systemctl", "reboot"].map(str::to_owned).to_vec())
    }
}

impl Machine {
    /// A machine whose files are under `root` and that `reboot`, a program and its arguments, restarts.
    pub fn new(root: impl Into<PathBuf>, reboot: Vec<String>) -> Self {
        Self {
            root: root.into(),
            reboot,
        }
    }

    /// This boot and whether the system waits for the next; `None` where the kernel tells no boot id.
    pub fn status(&self) -> Option<BootStatus> {
        let id = self.read("proc/sys/kernel/random/boot_id")?;
        Some(BootStatus {
            id,
            reboot_required: self.root.join("run/reboot-required").exists() || self.newer_kernel(),
        })
    }

    fn read(&self, path: &str) -> Option<String> {
        let text = std::fs::read_to_string(self.root.join(path)).ok()?;
        Some(text.trim().to_owned()).filter(|t| !t.is_empty())
    }

    /// Debian leaves no `reboot-required`: the kernel its `vmlinuz` link names, the one the next boot
    /// takes, is not the running one. A machine whose kernel is not from `/boot` never says so.
    fn newer_kernel(&self) -> bool {
        let Some(running) = self.read("proc/sys/kernel/osrelease") else {
            return false;
        };
        let running = format!("vmlinuz-{running}");
        self.root.join("boot").join(&running).exists()
            && ["boot/vmlinuz", "vmlinuz"]
                .iter()
                .filter_map(|link| std::fs::read_link(self.root.join(link)).ok())
                .filter_map(|kernel| kernel.file_name().map(Path::new).map(Path::to_path_buf))
                .any(|next| {
                    next != Path::new(&running) && self.root.join("boot").join(&next).exists()
                })
    }

    /// Reboots when `cfg` asks it of this boot.
    pub async fn follow(&self, cfg: &HostConfig) -> Result<()> {
        let Some(asked) = &cfg.reboot else {
            return Ok(());
        };
        if self.status().is_none_or(|boot| boot.id != asked.boot_id) {
            return Ok(());
        }
        note("rebooting: the control plane asked for it");
        let Some((program, args)) = self.reboot.split_first() else {
            return Err(AgentError::Runtime("no command reboots this host".into()));
        };
        let out = tokio::process::Command::new(program)
            .args(args)
            .output()
            .await?;
        if out.status.success() {
            return Ok(());
        }
        Err(AgentError::Runtime(format!(
            "the host did not reboot: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use blok_cloud_core::types::RebootSpec;

    fn machine(running: &str) -> (tempfile::TempDir, Machine) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for d in ["proc/sys/kernel/random", "boot", "run"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::write(root.join("proc/sys/kernel/random/boot_id"), "boot-1\n").unwrap();
        std::fs::write(
            root.join("proc/sys/kernel/osrelease"),
            format!("{running}\n"),
        )
        .unwrap();
        let mark = root.join("rebooted").display().to_string();
        let machine = Machine::new(root, vec!["touch".into(), mark]);
        (dir, machine)
    }

    fn kernel(root: &Path, version: &str, link: &str) {
        let name = format!("vmlinuz-{version}");
        std::fs::write(root.join("boot").join(&name), "").unwrap();
        let _ = std::fs::remove_file(root.join(link));
        std::os::unix::fs::symlink(name, root.join(link)).unwrap();
    }

    fn required(m: &Machine) -> bool {
        m.status().unwrap().reboot_required
    }

    #[test]
    fn a_reboot_is_due_by_ubuntus_file_or_by_a_newer_kernel() {
        let (dir, m) = machine("6.8.0-1");
        assert!(!required(&m));
        // A container or a machine that boots a kernel from outside knows nothing about its own.
        kernel(dir.path(), "6.8.0-2", "boot/vmlinuz");
        assert!(!required(&m));
        kernel(dir.path(), "6.8.0-1", "boot/vmlinuz");
        assert!(!required(&m));
        kernel(dir.path(), "6.8.0-2", "boot/vmlinuz");
        assert!(required(&m));
        kernel(dir.path(), "6.8.0-1", "boot/vmlinuz");
        assert!(!required(&m));
        std::fs::write(dir.path().join("run/reboot-required"), "").unwrap();
        assert!(required(&m));
    }

    #[tokio::test]
    async fn only_the_boot_the_config_names_is_ended() {
        let (dir, m) = machine("6.8.0-1");
        let mark = dir.path().join("rebooted");
        let mut cfg = HostConfig::default();
        m.follow(&cfg).await.unwrap();
        cfg.reboot = Some(RebootSpec {
            boot_id: "boot-0".into(),
        });
        m.follow(&cfg).await.unwrap();
        assert!(!mark.exists(), "that reboot already happened");
        cfg.reboot = Some(RebootSpec {
            boot_id: "boot-1".into(),
        });
        m.follow(&cfg).await.unwrap();
        assert!(mark.exists());
        let broken = Machine::new(dir.path(), vec!["false".into()]);
        assert!(broken.follow(&cfg).await.is_err());
    }
}
