//! Freezing a Podman instance to disk with gVisor (CLOUD-263, ADR 0058).
//!
//! An instance that may sleep runs under `runsc`, through a small script Podman takes for its OCI
//! runtime: `runsc checkpoint` writes the sandbox (memory, workers and files in `/tmp`) into the
//! instance's folder and ends it; the next start of the same unit makes a new container, and the
//! script restores that image into it instead of starting the app. An image is used once and only in
//! the boot it was made in; when it cannot be restored the unit starts the app from nothing.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::Frozen;
use super::podman::run;
use crate::control::LogLine;
use crate::fsutil::{private_dir, write_atomic, write_secret};
use crate::render::shell_quote;
use crate::{AgentError, Result};

/// Where a host's installation puts gVisor.
pub const RUNSC: &str = "/usr/local/lib/blok-gvisor/runsc";
/// Its state folder: not the default one, which other tools may use.
const STATE: &str = "/run/blok-runsc";
const BOOT_ID: &str = "/proc/sys/kernel/random/boot_id";
/// `serve` works again 15 s after it prepared its freeze.
const CHECKPOINT_WITHIN: Duration = Duration::from_secs(12);

/// The folder of one instance that may sleep.
#[derive(Debug, Clone)]
pub(super) struct Home {
    dir: PathBuf,
}

impl Home {
    pub fn new(root: &Path, instance: &str) -> Self {
        Self {
            dir: root.join(instance),
        }
    }

    /// The script Podman runs as this instance's OCI runtime.
    pub fn runtime(&self) -> PathBuf {
        self.dir.join("runsc")
    }

    /// Where an agent before 3.0.0-beta.40 had the instance's output go.
    fn old_log(&self) -> PathBuf {
        self.dir.join("app.log")
    }

    fn image(&self) -> PathBuf {
        self.dir.join("image")
    }

    /// The folder and its script, with no image: the next start is a cold one.
    pub fn prepare(&self) -> Result<()> {
        private_dir(&self.dir)?;
        self.discard()?;
        write_atomic(&self.runtime(), self.script().as_bytes(), 0o700)
    }

    fn script(&self) -> String {
        let dir = shell_quote(&self.dir.to_string_lossy());
        format!(
            "#!/bin/sh\n\
             # Written by blokctl agent. Podman's OCI runtime for one instance: gVisor, starting from\n\
             # the frozen image when there is one of this boot. An image is used once.\n\
             home={dir}\n\
             for last; do :; done\n\
             case \" $* \" in *\" start \"*)\n\
             \x20 if [ -d \"$home/image\" ] && [ \"$(cat \"$home/image/boot\")\" = \"$(cat {BOOT_ID})\" ]; then\n\
             \x20   rm -rf \"$home/used\" && mv \"$home/image\" \"$home/used\" || exit 1\n\
             \x20   exec {RUNSC} --root={STATE} --platform=systrap --network=sandbox restore --detach --image-path=\"$home/used\" \"$last\"\n\
             \x20 fi ;;\n\
             esac\n\
             exec {RUNSC} --root={STATE} --platform=systrap --network=sandbox \"$@\"\n"
        )
    }

    /// Drops the frozen image, and what is left of one that was restored.
    pub fn discard(&self) -> Result<()> {
        for name in ["image", "used", "writing"] {
            match std::fs::remove_dir_all(self.dir.join(name)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        Ok(())
    }

    pub fn remove(&self) -> Result<()> {
        match std::fs::remove_dir_all(&self.dir) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    /// The instance's image, when the next start restores it.
    pub fn frozen(&self) -> Option<Frozen> {
        let boot = std::fs::read_to_string(self.image().join("boot")).ok()?;
        if boot != std::fs::read_to_string(BOOT_ID).ok()? {
            return None;
        }
        let text = std::fs::read_to_string(self.image().join("frozen.json")).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// Freezes the container `id`, which ends it. The image takes its name only once it is whole.
    pub async fn checkpoint(&self, id: &str, frozen: &Frozen) -> Result<()> {
        self.discard()?;
        let writing = self.dir.join("writing");
        private_dir(&writing)?;
        let root = format!("--root={STATE}");
        let to = format!("--image-path={}", writing.display());
        let args = [RUNSC, &root, "checkpoint", &to, id];
        tokio::time::timeout(CHECKPOINT_WITHIN, run(&args))
            .await
            .map_err(|_| AgentError::Runtime(format!("runsc checkpoint {id}: too slow")))??;
        write_secret(&writing.join("frozen.json"), &serde_json::to_vec(frozen)?)?;
        write_secret(&writing.join("boot"), &std::fs::read(BOOT_ID)?)?;
        std::fs::rename(&writing, self.image())?;
        Ok(())
    }

    /// The last `tail` lines of the instance's output, kept across its containers in `file`
    /// (`k8s-file`: `<time> <stream> <F|P> <text>`).
    pub fn logs(&self, file: Option<PathBuf>, tail: u32) -> Result<Vec<LogLine>> {
        let text = std::fs::read(file.unwrap_or_else(|| self.old_log()))?;
        let text = String::from_utf8_lossy(&text);
        let lines: Vec<&str> = text.lines().collect();
        let skip = lines
            .len()
            .saturating_sub(usize::try_from(tail).unwrap_or(usize::MAX));
        Ok(lines[skip..].iter().filter_map(|l| parse_log(l)).collect())
    }
}

pub(crate) fn parse_log(line: &str) -> Option<LogLine> {
    let mut parts = line.splitn(4, ' ');
    let (at, stream, _whole) = (parts.next()?, parts.next()?, parts.next()?);
    Some(LogLine {
        at: at.to_owned(),
        stream: stream.to_owned(),
        text: parts.next().unwrap_or("").to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_image_of_another_boot_is_not_restored() -> Result<()> {
        let root = std::env::temp_dir().join(format!("blok-frozen-{}", std::process::id()));
        let home = Home::new(&root, "ins_1");
        home.prepare()?;
        assert!(home.frozen().is_none());
        private_dir(&home.image())?;
        let frozen = Frozen::default();
        write_secret(
            &home.image().join("frozen.json"),
            &serde_json::to_vec(&frozen)?,
        )?;
        write_secret(&home.image().join("boot"), &std::fs::read(BOOT_ID)?)?;
        assert_eq!(home.frozen(), Some(frozen));
        write_secret(&home.image().join("boot"), b"another\n")?;
        assert!(home.frozen().is_none());
        home.prepare()?;
        assert!(!home.image().exists(), "a cold start leaves no image");
        std::fs::write(
            home.old_log(),
            "2026-12-23T02:00:00Z stdout F hello world\n",
        )?;
        assert_eq!(home.logs(None, 5)?[0].text, "hello world");
        home.remove()?;
        std::fs::remove_dir_all(&root)?;
        Ok(())
    }
}
