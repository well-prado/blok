//! Sandboxes on Podman and gVisor. No systemd unit: a sandbox is started once and nothing but the
//! agent may start it again.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use blok_cloud_core::sandbox::{
    SandboxFiles, SandboxReason, SandboxSecrets, SandboxSpec, metadata_url, sandbox_args,
    sandbox_interface, sandbox_subnet,
};
use tokio::process::Command;
use tokio::sync::RwLock;

use super::host::{Hold, Process, SandboxHost, StartError};
use super::store::Store;
use crate::control::LogLine;
use crate::fsutil::{private_dir, write_atomic, write_secret};
use crate::render::{render_err, shell_quote};
use crate::runtime::{RUNSC, ensure_id_ranges, parse_log, podman_run as run, render_env_file};
use crate::{AgentError, Result, check_id, note};

/// The state folder of the sandboxes' `runsc`.
const STATE: &str = "/run/blok-sandboxes";
/// Copies of gVisor by release. The sandbox's own user runs it, so not in the agent's closed folder.
const RELEASES: &str = "/usr/local/lib/blok-sandbox-gvisor";
/// Below this much free disk, in percent, images no container uses go; below the second, no start.
const FREE_DISK: (u64, u64) = (25, 15);
/// How often a running sandbox's process is looked at: one read of `/proc`.
const LOOK_EVERY: Duration = Duration::from_millis(100);

/// How often the network of one sandbox is asked for while others come and go.
const NETWORK_TRIES: u32 = 10;

/// Podman with gVisor, and the folders of [`Store`].
#[derive(Debug, Clone)]
pub struct PodmanSandboxes {
    store: Store,
    /// Where env files and registry logins are while Podman reads them (tmpfs).
    run_dir: PathBuf,
    /// Read while an image is pulled and not in use yet, written while unused ones go.
    images: Arc<RwLock<()>>,
    free_disk: (u64, u64),
}

impl PodmanSandboxes {
    /// Fails when this host has no gVisor: there is no other way to run one.
    pub async fn new(store: Store, run_dir: impl Into<PathBuf>) -> Result<Self> {
        let run_dir = run_dir.into();
        private_dir(&run_dir)?;
        let host = Self {
            store,
            run_dir,
            images: Arc::default(),
            free_disk: FREE_DISK,
        };
        let current = host.gvisor().await?;
        host.remove_old_releases(&current)?;
        ensure_id_ranges()?;
        Ok(host)
    }

    /// Leaves the images of this machine alone, however full its disk: for tests.
    #[must_use]
    pub const fn keep_images(mut self) -> Self {
        self.free_disk = (0, 0);
        self
    }

    /// A copy of the host's gVisor, by release: a frozen sandbox only comes back under the one that
    /// froze it, and an upgrade of the host replaces the installed one.
    async fn gvisor(&self) -> Result<PathBuf> {
        let version = run(&[RUNSC, "--version"]).await?;
        let release = version
            .lines()
            .next()
            .and_then(|l| l.rsplit(' ').next())
            .filter(|r| r.starts_with("release-") && r.len() < 64 && !r.contains('/'))
            .ok_or_else(|| AgentError::Runtime(format!("{RUNSC}: unknown version {version:?}")))?;
        let all = Path::new(RELEASES);
        let to = all.join(release);
        if to.join("runsc").is_file() {
            return Ok(to);
        }
        std::fs::create_dir_all(all)?;
        let from = Path::new(RUNSC).parent().unwrap_or_else(|| Path::new("/"));
        let new = all.join(format!("new-{release}"));
        let (from, new_s) = (format!("{}/.", from.display()), new.to_string_lossy());
        std::fs::create_dir_all(&new)?;
        run(&["cp", "-a", &from, &new_s]).await?;
        std::fs::rename(&new, &to)?;
        Ok(to)
    }

    /// Deletes the releases no sandbox here was started with.
    fn remove_old_releases(&self, current: &Path) -> Result<()> {
        let mut scripts = String::new();
        for entry in std::fs::read_dir(self.store.root())? {
            scripts += &std::fs::read_to_string(entry?.path().join("runsc")).unwrap_or_default();
        }
        for entry in std::fs::read_dir(RELEASES)? {
            let release = entry?.path();
            if release != current && !scripts.contains(&*release.to_string_lossy()) {
                remove_dir(&release)?;
            }
        }
        Ok(())
    }

    fn file(&self, id: &str, name: &str) -> PathBuf {
        self.store.dir(id).join(name)
    }

    /// The script Podman runs as this sandbox's OCI runtime. It starts the process at most once, ever;
    /// every later start restores the frozen image, or fails.
    fn script(&self, id: &str, disk_mb: u64, gvisor: &Path) -> String {
        let home = shell_quote(&self.store.dir(id).to_string_lossy());
        let runsc = shell_quote(&gvisor.join("runsc").to_string_lossy());
        format!(
            "#!/bin/sh\n\
             # Written by blokctl agent. Podman's OCI runtime for one sandbox.\n\
             home={home}\n\
             runsc() {{\n\
             \x20 exec {runsc} --root={STATE} --platform=systrap --network=sandbox --overlay2=root:self,size={disk_mb}m \"$@\"\n\
             }}\n\
             for last; do :; done\n\
             case \" $* \" in *\" start \"*)\n\
             \x20 if [ -d \"$home/image\" ]; then\n\
             \x20   mv \"$home/image\" \"$home/used\" || exit 1\n\
             \x20   runsc restore --detach --image-path=\"$home/used\" \"$last\"\n\
             \x20 fi\n\
             \x20 if [ -e \"$home/started\" ]; then echo 'this sandbox ran already' >&2; exit 1; fi\n\
             \x20 : > \"$home/started\" || exit 1 ;;\n\
             esac\n\
             runsc \"$@\"\n"
        )
    }

    async fn fetch(&self, spec: &SandboxSpec, secrets: &SandboxSecrets) -> Result<()> {
        if run(&["podman", "image", "exists", &spec.image])
            .await
            .is_ok()
        {
            return Ok(());
        }
        let home = self.store.dir(&spec.id);
        let Some(login) = &secrets.registry else {
            return podman(&home, &["pull", "--quiet", &spec.image]).await;
        };
        let host = spec.image.split('/').next().unwrap_or("");
        let auth = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            format!("{}:{}", login.username, login.password),
        );
        let file = self.run_dir.join(format!("{}.auth.json", spec.id));
        let _gone = RemoveFile(&file);
        let text = serde_json::json!({ "auths": { host: { "auth": auth } } });
        write_secret(&file, text.to_string().as_bytes())?;
        let authfile = format!("--authfile={}", file.display());
        podman(&home, &["pull", "--quiet", &authfile, &spec.image]).await
    }

    /// Frees images nobody runs when the disk is short; refuses when that is not enough.
    async fn make_room(&self) -> Result<()> {
        if free_percent(self.store.root()) < self.free_disk.0 {
            // Another sandbox holds an image it has not started yet: the next one cleans.
            if let Ok(_alone) = self.images.try_write() {
                run(&["podman", "image", "prune", "--all", "--force"]).await?;
            }
        }
        let free = free_percent(self.store.root());
        if free < self.free_disk.1 {
            return Err(AgentError::Runtime(format!(
                "the host has {free}% of its disk free, and starts nothing below {}%",
                self.free_disk.1
            )));
        }
        Ok(())
    }

    async fn create_network(&self, id: &str, slot: u16) -> Result<()> {
        let (interface, subnet) = (sandbox_interface(slot), sandbox_subnet(slot));
        // The slot is nobody's, so a bridge still there was left by one that did not go cleanly. Podman
        // would refuse its subnet, for this sandbox and every later one of the slot.
        remove_bridge(id, &interface).await?;
        let create = ["podman", "network", "create", "--disable-dns"];
        let named = ["--interface-name", &interface, "--subnet", &subnet, id];
        let create = [&create[..], &["--opt", "isolate=true"], &named].concat();
        let mut tries = 1;
        loop {
            match run(&create).await {
                Err(e) if tries < NETWORK_TRIES && interfaces_moved(&e.to_string()) => tries += 1,
                done => return done.map(drop),
            }
        }
    }

    async fn launch(&self, spec: &SandboxSpec, slot: u16, secrets: &SandboxSecrets) -> Result<()> {
        let gvisor = self.gvisor().await?;
        let runtime = self.file(&spec.id, "runsc");
        private_dir(&self.store.dir(&spec.id))?;
        write_atomic(
            &runtime,
            self.script(&spec.id, spec.disk_mb, &gvisor).as_bytes(),
            0o700,
        )?;
        let url = metadata_url(slot);
        let mut env = secrets.env.clone();
        for value in env.values_mut() {
            *value = value.replace("{{sandbox.metadata_url}}", &url);
        }
        env.insert("BLOK_SANDBOX_ID".into(), spec.id.clone());
        env.insert("BLOK_SANDBOX_METADATA_URL".into(), url);
        let env_file = self.run_dir.join(format!("{}.env", spec.id));
        let _gone = RemoveFile(&env_file);
        write_secret(&env_file, render_env_file(&env)?.as_bytes())?;
        self.create_network(&spec.id, slot).await?;
        let log = self.file(&spec.id, "log");
        let files = SandboxFiles {
            runtime: &runtime.to_string_lossy(),
            env_file: &env_file.to_string_lossy(),
            log: &log.to_string_lossy(),
        };
        let args = sandbox_args(spec, &files).map_err(render_err)?;
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        podman(&self.store.dir(&spec.id), &args).await
    }

    async fn inspect(&self, id: &str, format: &str) -> Result<String> {
        check_id("sandbox", id)?;
        let format = format!("--format={format}");
        run(&["podman", "container", "inspect", &format, id])
            .await
            .map(|out| out.trim().to_owned())
    }
}

/// Runs `podman`, killed when it is dropped. Its error is what Podman said last, without the command:
/// it goes to the sandbox's owner. It runs in the sandbox's folder, where its monitor leaves a file when
/// the memory runs out.
async fn podman(home: &Path, args: &[&str]) -> Result<()> {
    let out = Command::new("podman")
        .args(args)
        .current_dir(home)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await?;
    if out.status.success() {
        return Ok(());
    }
    let error = String::from_utf8_lossy(&out.stderr);
    let last = error.trim().lines().last().unwrap_or("no reason given");
    Err(AgentError::Runtime(last.chars().take(500).collect()))
}

/// Podman lists the host's interfaces and then their addresses, and gives up, having made nothing, when an
/// interface of another sandbox appeared in between.
fn interfaces_moved(error: &str) -> bool {
    error.contains("no such network interface")
}

/// Deletes the bridge of a sandbox that is gone, with what is plugged into it, when it is still there.
async fn remove_bridge(id: &str, bridge: &str) -> Result<()> {
    let at = Path::new("/sys/class/net").join(bridge);
    if !bridge.starts_with("blksb") || !at.exists() {
        return Ok(());
    }
    note(&format!(
        "sandbox {id}: {bridge} was left behind, removing it"
    ));
    for port in std::fs::read_dir(at.join("brif"))? {
        let port = port?.file_name();
        run(&["ip", "link", "delete", &port.to_string_lossy()]).await?;
    }
    run(&["ip", "link", "delete", bridge]).await.map(drop)
}

/// Deletes a file when it goes out of scope, however that comes.
struct RemoveFile<'a>(&'a Path);

impl Drop for RemoveFile<'_> {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.0);
    }
}

fn free_percent(path: &Path) -> u64 {
    nix::sys::statvfs::statvfs(path).map_or(100, |s| {
        #[allow(clippy::useless_conversion)]
        let (free, all) = (u64::from(s.blocks_available()), u64::from(s.blocks()));
        (free * 100).checked_div(all).unwrap_or(100)
    })
}

/// Whether a registry says the image is not there, or not for this login.
fn no_such_image(error: &str) -> bool {
    let error = error.to_ascii_lowercase();
    // The host's own way out, which says nothing of the image.
    if error.contains("proxy authentication required") {
        return false;
    }
    [
        "manifest unknown",
        "not found",
        "unauthorized",
        "authentication required",
        "denied",
        "name unknown",
        "invalid reference",
    ]
    .iter()
    .any(|e| error.contains(e))
}

/// `<status>|<pid>|<exit code>` of `podman inspect`.
fn parse_process(line: &str) -> Option<Process> {
    let mut parts = line.trim().split('|');
    let status = parts.next()?;
    let pid: u32 = parts.next()?.parse().ok()?;
    let code = parts.next()?.parse().ok()?;
    Some(match status {
        "running" | "paused" | "stopping" if pid > 0 => Process::Running(pid),
        "exited" | "stopped" => Process::Ended(code),
        _ => Process::Lost,
    })
}

#[async_trait]
impl SandboxHost for PodmanSandboxes {
    async fn pull(
        &self,
        spec: &SandboxSpec,
        secrets: &SandboxSecrets,
    ) -> std::result::Result<Hold, StartError> {
        let error = |e: AgentError| {
            let message = e.to_string();
            StartError {
                reason: SandboxReason::StartFailed,
                message,
            }
        };
        self.make_room().await.map_err(error)?;
        let hold = Arc::clone(&self.images).read_owned().await;
        self.fetch(spec, secrets).await.map_err(|e| {
            let mut e = error(e);
            if no_such_image(&e.message) {
                e.reason = SandboxReason::ImageNotFound;
            }
            e
        })?;
        Ok(Hold(Some(hold)))
    }

    async fn start(&self, spec: &SandboxSpec, slot: u16, secrets: &SandboxSecrets) -> Result<()> {
        check_id("sandbox", &spec.id)?;
        // What an agent that stopped half way through left.
        self.remove(&spec.id, 0).await?;
        self.launch(spec, slot, secrets).await
    }

    fn started(&self, id: &str) -> bool {
        self.file(id, "started").exists()
    }

    async fn process(&self, id: &str) -> Process {
        let format = "{{.State.Status}}|{{.State.Pid}}|{{.State.ExitCode}}";
        match self.inspect(id, format).await {
            Ok(line) => match parse_process(&line).unwrap_or(Process::Lost) {
                // It went down with the agent while it was written to disk.
                Process::Ended(_) if self.file(id, "writing").exists() => Process::Lost,
                process => process,
            },
            Err(_) => Process::Lost,
        }
    }

    async fn ended(&self, pid: u32) {
        let proc = PathBuf::from(format!("/proc/{pid}"));
        while proc.exists() {
            tokio::time::sleep(LOOK_EVERY).await;
        }
    }

    async fn freeze(&self, id: &str) -> Result<()> {
        let container = self.inspect(id, "{{.Id}}").await?;
        let writing = self.file(id, "writing");
        for left in [&writing, &self.file(id, "used")] {
            remove_dir(left)?;
        }
        private_dir(&writing)?;
        let script = self.file(id, "runsc");
        let to = format!("--image-path={}", writing.display());
        if let Err(e) = run(&[&script.to_string_lossy(), "checkpoint", &to, &container]).await {
            remove_dir(&writing)?;
            return Err(e);
        }
        std::fs::rename(&writing, self.file(id, "image"))?;
        // Podman takes its network down once it sees the end; a start before that would fail.
        run(&["podman", "wait", "--condition=exited", id])
            .await
            .map(drop)
    }

    fn frozen(&self, id: &str) -> bool {
        self.file(id, "image").is_dir()
    }

    async fn thaw(&self, id: &str) -> Result<()> {
        check_id("sandbox", id)?;
        podman(&self.store.dir(id), &["start", id]).await?;
        remove_dir(&self.file(id, "used"))
    }

    async fn kill(&self, id: &str, grace_secs: u32) -> Result<()> {
        check_id("sandbox", id)?;
        let grace = format!("--time={grace_secs}");
        run(&["podman", "stop", "--ignore", &grace, id])
            .await
            .map(drop)
    }

    async fn remove(&self, id: &str, grace_secs: u32) -> Result<()> {
        check_id("sandbox", id)?;
        // Podman ends a container through its runtime, which a lost data folder took along.
        let home = self.store.dir(id);
        let known = home.exists();
        let lost = !home.join("runsc").exists();
        if lost && run(&["podman", "container", "exists", id]).await.is_ok() {
            private_dir(&home)?;
            let script = self.script(id, 1, &self.gvisor().await?);
            write_atomic(&home.join("runsc"), script.as_bytes(), 0o700)?;
        }
        let grace = format!("--time={grace_secs}");
        run(&["podman", "rm", "--force", "--ignore", &grace, id]).await?;
        if !known {
            remove_dir(&home)?;
        }
        let interface = "--format={{.NetworkInterface}}";
        if let Ok(interface) = run(&["podman", "network", "inspect", interface, id]).await {
            let gone = run(&["podman", "network", "rm", id]).await;
            // The bridge goes with it, but for one whose container Podman could not take off it.
            remove_bridge(id, interface.trim()).await?;
            gone?;
        }
        Ok(())
    }

    async fn list(&self) -> Result<Vec<String>> {
        let args = ["podman", "ps", "--all", "--filter", "label=blok.sandbox"];
        let out = run(&[&args[..], &["--format", "{{.Names}}"]].concat()).await?;
        let ids = out.lines().map(str::trim).filter(|id| crate::valid_id(id));
        Ok(ids.map(str::to_owned).collect())
    }

    fn logs(&self, id: &str, tail: u32) -> Vec<LogLine> {
        let Ok(text) = std::fs::read(self.file(id, "log")) else {
            return Vec::new();
        };
        let text = String::from_utf8_lossy(&text);
        let lines: Vec<LogLine> = text.lines().filter_map(parse_log).collect();
        let tail = usize::try_from(tail).unwrap_or(usize::MAX);
        lines[lines.len().saturating_sub(tail)..].to_vec()
    }
}

fn remove_dir(dir: &Path) -> Result<()> {
    match std::fs::remove_dir_all(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// Keeps little of what sandboxes write in memory before it goes to the disk. The disk of one is a file
/// that belongs to no memory limit's share of unwritten pages, so with the kernel's own setting (a fifth
/// of the machine) it could fill its whole limit with them and be killed for its memory. For the whole
/// machine, which runs nothing else.
pub fn write_back_early() {
    for (name, bytes) in [
        ("dirty_background_bytes", 16 << 20),
        ("dirty_bytes", 48 << 20),
    ] {
        let file = format!("/proc/sys/vm/{name}");
        if let Err(e) = std::fs::write(&file, i32::to_string(&bytes)) {
            note(&format!(
                "{file}: {e}: a sandbox that writes a lot at once may run out of memory"
            ));
        }
    }
}

/// Loads the firewall around the sandboxes (`nft -f`).
pub async fn load_firewall(store: &Store, allow: &[String]) -> Result<()> {
    let rules = blok_cloud_core::sandbox::sandbox_nftables(allow).map_err(render_err)?;
    if !allow.is_empty() {
        note(&format!(
            "sandboxes may reach {}: --sandbox-allow is on",
            allow.join(", ")
        ));
    }
    let file = store.root().join("sandboxes.nft");
    write_secret(&file, rules.as_bytes())?;
    run(&["nft", "-f", &file.to_string_lossy()]).await.map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_podman_says_of_it() {
        assert_eq!(parse_process("running|42|0\n"), Some(Process::Running(42)));
        assert_eq!(parse_process("exited|0|7"), Some(Process::Ended(7)));
        assert_eq!(parse_process("created|0|0"), Some(Process::Lost));
        assert_eq!(parse_process("running|0|0"), Some(Process::Lost));
        assert_eq!(parse_process(""), None);
    }

    #[test]
    fn tells_when_other_sandboxes_were_in_the_way() {
        assert!(interfaces_moved(
            "podman network create sbx_1 exited with exit status: 125: Error: route ip+net: no such network interface"
        ));
        assert!(!interfaces_moved(
            "Error: subnet 10.92.0.0/30 is already used on the host or by another config"
        ));
    }

    #[test]
    fn tells_a_missing_image_from_an_outage() {
        assert!(no_such_image("reading manifest 1 in r/x: manifest unknown"));
        assert!(no_such_image("unauthorized: authentication required"));
        assert!(no_such_image(
            "Error: initializing source docker://r/x:1: authentication required"
        ));
        assert!(!no_such_image("Proxy Authentication Required"));
        assert!(!no_such_image("dial tcp: i/o timeout"));
    }
}
