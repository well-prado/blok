//! [`PodmanRuntime`]: each instance is a Quadlet `.container` unit under `/etc/containers/systemd`,
//! started and stopped with `systemctl`. Commands run with an argument vector (no shell); the
//! line logged for each is shell-quoted.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use blok_cloud_core::types::{InstanceSpec, JobSpec};
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;

use super::gvisor::{Home, RUNSC};
use super::{Frozen, ImageStream, JobRun, Runtime, Stats};
use crate::control::LogLine;
use blok_cloud_core::render::{
    JOB_DISK_BYTES, JOB_SLOTS, LOG_ARGS, Sleeper, app_address, app_network, app_subnet, job_args,
    job_subnet, quadlet,
};

use crate::history::{live_dir, live_file, live_files};
use crate::peer::PeerImages;
use crate::render::{render_err, shell_line, unit_name};
use crate::{AgentError, Result, check_id, note};

/// Podman through Quadlet and systemd.
#[derive(Debug, Clone)]
pub struct PodmanRuntime {
    unit_dir: PathBuf,
    peers: Option<PeerImages>,
    /// Where the images of sleeping instances go.
    frozen: PathBuf,
    /// Where the instances' output goes, a folder per app.
    live: PathBuf,
}

impl Default for PodmanRuntime {
    fn default() -> Self {
        Self::new("/etc/containers/systemd")
    }
}

impl PodmanRuntime {
    pub fn new(unit_dir: impl Into<PathBuf>) -> Self {
        Self {
            unit_dir: unit_dir.into(),
            peers: None,
            frozen: PathBuf::from("/var/lib/blok-agent/frozen"),
            live: live_dir(Path::new("/var/lib/blok-agent/logs")),
        }
    }

    /// Keeps the images of sleeping instances under `dir`.
    #[must_use]
    pub fn with_frozen(mut self, dir: PathBuf) -> Self {
        self.frozen = dir;
        self
    }

    /// Has the instances write their output under `live` ([`crate::history`]).
    #[must_use]
    pub fn with_live(mut self, live: PathBuf) -> Self {
        self.live = live;
        self
    }

    /// The instance's live file, if it has one: an app's folder holds it.
    fn live_of(&self, instance: &str) -> Option<PathBuf> {
        let mut files = live_files(&self.live).ok()?.into_iter();
        files.find_map(|(_, id, path)| (id == instance).then_some(path))
    }

    fn home(&self, instance: &str) -> Home {
        Home::new(&self.frozen, instance)
    }

    /// The unit of `spec`, whose image Podman has.
    fn unit(&self, spec: &InstanceSpec, bind: &str, env: &str) -> Result<String> {
        let runtime = self.home(&spec.id).runtime();
        let sleeper = Sleeper {
            runtime: &runtime.to_string_lossy(),
        };
        let log = live_file(&self.live, &spec.app, &spec.id);
        let sleeper = spec.sleep.map(|_| &sleeper);
        quadlet(spec, bind, env, &log.to_string_lossy(), sleeper).map_err(render_err)
    }

    /// Asks the mesh's other hosts for an image this one lacks, before a registry.
    #[must_use]
    pub fn with_peers(mut self, peers: PeerImages) -> Self {
        self.peers = Some(peers);
        self
    }

    /// What Podman calls `image` here once it has it: the reference itself, or the image's ID when
    /// a builder host made it (`apps/shop@sha256:<id>`: no registry gave it a manifest digest).
    async fn ensure_image(&self, image: &str) -> Result<String> {
        if exists(image).await {
            return Ok(image.to_owned());
        }
        if let Some(id) = digest_of(image)
            && exists(id).await
        {
            return keep(image, id).await;
        }
        if let (Some(peers), Some(id)) = (&self.peers, digest_of(image)) {
            match peers.fetch(id).await {
                Ok(Some(stream)) => load_image(stream).await?,
                Ok(None) => {}
                Err(e) => crate::note(&format!("{image} from a peer: {e}")),
            }
            if exists(id).await {
                return keep(image, id).await;
            }
        }
        if !names_registry(image) {
            return Err(AgentError::Runtime(format!(
                "{image} was built on another host and no mesh peer gave it"
            )));
        }
        run(&["podman", "pull", "--quiet", image]).await?;
        Ok(image.to_owned())
    }

    fn unit_file(&self, instance: &str) -> PathBuf {
        self.unit_dir.join(format!("blok-{instance}.container"))
    }
}

/// The ids `UserNS=auto` takes each instance's range from: Podman wants them under the name
/// `containers`, and no distribution ships that line. The upper half of the ids, as Podman's manual
/// says, so 32,768 instances of 65,536 ids each.
fn ensure_id_range(file: &Path) -> Result<()> {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    if text.lines().any(|l| l.starts_with("containers:")) {
        return Ok(());
    }
    let sep = if text.is_empty() || text.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    let text = format!("{text}{sep}containers:2147483647:2147483648\n");
    crate::fsutil::write_atomic(file, text.as_bytes(), 0o644)
}

/// [`ensure_id_range`] for users and groups.
pub(crate) fn ensure_id_ranges() -> Result<()> {
    ensure_id_range(Path::new("/etc/subuid"))?;
    ensure_id_range(Path::new("/etc/subgid"))
}

/// The network of the instance on `port`. It stays after the instance: the port's next one has the
/// same subnet, and with no container on it there is no interface either. Podman's own DNS is off,
/// since it would listen on the host, where the firewall drops it.
async fn create_network(port: u16) -> Result<()> {
    let (name, subnet) = (app_network(port), app_subnet(port));
    if network_exists(&name).await {
        return Ok(());
    }
    make_network(&name, &subnet).await
}

async fn network_exists(name: &str) -> bool {
    run(&["podman", "network", "exists", name]).await.is_ok()
}

async fn make_network(name: &str, subnet: &str) -> Result<()> {
    let create = ["podman", "network", "create", "--disable-dns"];
    let args = ["--opt", "isolate=true", "--subnet", subnet, name];
    run(&[&create[..], &args[..]].concat()).await?;
    Ok(())
}

/// The network of one job, on the first free subnet: Podman refuses one that is taken.
async fn create_job_network(name: &str) -> Result<()> {
    if network_exists(name).await {
        return Ok(());
    }
    let mut last = Ok(());
    for slot in 0..JOB_SLOTS {
        last = make_network(name, &job_subnet(slot)).await;
        match &last {
            Err(AgentError::Runtime(e)) if e.contains("already used") => {}
            _ => return last,
        }
    }
    last
}

/// `status|exit code|finished at` of `podman inspect` → where the job is.
fn parse_job_state(line: &str) -> Option<JobRun> {
    let mut parts = line.trim().split('|');
    let status = parts.next()?;
    let code = parts.next()?.parse().ok()?;
    let ended = parts.next().is_some_and(|at| !at.starts_with("0001-"));
    Some(match status {
        "running" | "stopping" | "paused" => JobRun::Running,
        "exited" | "stopped" if ended => JobRun::Exited(code),
        _ => JobRun::Lost,
    })
}

/// The files and folders a job may make: a disk also ends when its inodes do.
const JOB_FILES: usize = 200_000;
const LOOK_EVERY: Duration = Duration::from_millis(200);

/// Whether `dir` gets past what a job may write within `time`. It looks about five times a second,
/// less when counting takes longer than that.
async fn grows_over(dir: PathBuf, time: Duration) -> Result<bool> {
    let until = Instant::now() + time;
    loop {
        let (began, at) = (Instant::now(), dir.clone());
        let over = tokio::task::spawn_blocking(move || is_over(&at, JOB_DISK_BYTES, JOB_FILES))
            .await
            .map_err(|e| AgentError::Runtime(format!("disk use of {}: {e}", dir.display())))?;
        if over {
            return Ok(true);
        }
        let left = until.saturating_duration_since(Instant::now());
        tokio::time::sleep(left.min(LOOK_EVERY.max(began.elapsed() * 4))).await;
        if Instant::now() >= until {
            return Ok(false);
        }
    }
}

/// Whether what is under `dir` takes more than `bytes` of disk, or is more than `files` entries.
/// It stops counting there, follows no link and skips what vanishes meanwhile.
fn is_over(dir: &Path, bytes: u64, files: usize) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    let (mut used, mut seen) = (0_u64, 0_usize);
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            // `DirEntry::metadata` does not follow a link.
            let Ok(meta) = entry.metadata() else { continue };
            seen += 1;
            used = used.saturating_add(meta.blocks().saturating_mul(512));
            if used > bytes || seen > files {
                return true;
            }
            if meta.is_dir() {
                dirs.push(entry.path());
            }
        }
    }
    false
}

/// Runs `args` and answers its stdout; a non-zero exit is an error carrying stderr.
pub(crate) async fn run(args: &[&str]) -> Result<String> {
    let out = output(args).await?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    Err(failed(args, &out))
}

async fn output(args: &[&str]) -> Result<Output> {
    let (program, rest) = args
        .split_first()
        .ok_or_else(|| AgentError::Invalid("empty command".into()))?;
    Command::new(program)
        .args(rest)
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|e| AgentError::Runtime(format!("{}: {e}", shell_line(args))))
}

/// The error of `args`, which ended with `out`.
fn failed(args: &[&str], out: &Output) -> AgentError {
    let err = String::from_utf8_lossy(&out.stderr);
    let tail: String = err
        .chars()
        .rev()
        .take(500)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    AgentError::Runtime(format!(
        "{} exited with {}: {}",
        shell_line(args),
        out.status,
        tail.trim()
    ))
}

/// Whether the unit runs, from what `systemctl is-active` printed. `None` when it printed no state:
/// systemd did not answer, which happens while it takes itself up again after an update of the
/// system (CLOUD-588), and says nothing about the unit.
fn active(printed: &str) -> Option<bool> {
    match printed.trim() {
        "" => None,
        state => Some(matches!(state, "active" | "reloading" | "refreshing")),
    }
}

/// Whether the reference starts with a registry's host; an image a builder host made
/// (`apps/shop@sha256:<id>`) does not, so there is nowhere to pull it from.
fn names_registry(image: &str) -> bool {
    image
        .split_once('/')
        .is_some_and(|(host, _)| host.contains(['.', ':']) || host == "localhost")
}

async fn exists(image: &str) -> bool {
    run(&["podman", "image", "exists", image]).await.is_ok()
}

/// `repo@sha256:<hex>` → `sha256:<hex>`.
fn digest_of(image: &str) -> Option<&str> {
    let (_, digest) = image.rsplit_once('@')?;
    crate::peer::valid_digest(digest).then_some(digest)
}

/// Names the image `id` after its reference and answers the ID. A peer's copy comes without a name,
/// and `podman image prune` deletes such an image while no container uses it: Ubuntu runs one at
/// every boot and every day (`podman-auto-update`).
async fn keep(image: &str, id: &str) -> Result<String> {
    if let Some(name) = kept_name(image) {
        run(&["podman", "tag", id, &name]).await?;
    }
    Ok(id.to_owned())
}

/// `apps/shop@sha256:<hex>` → `apps/shop:<hex>`.
fn kept_name(image: &str) -> Option<String> {
    let hex = digest_of(image)?.strip_prefix("sha256:")?;
    let (repo, _) = image.rsplit_once('@')?;
    Some(format!("{repo}:{hex}"))
}

/// The names under `localhost/apps/` (what this agent builds or copies) of the images that neither
/// `keep` nor a container (`used`, their image IDs) names. `images` has a line `<id> <name>` each.
fn unused_images<'a>(images: &'a str, used: &str, keep: &BTreeSet<String>) -> Vec<&'a str> {
    let hex = |id: &str| id.trim().trim_start_matches("sha256:").to_owned();
    let lines: Vec<(String, &str)> = images
        .lines()
        .filter_map(|l| l.trim().split_once(' '))
        .map(|(id, name)| (hex(id), name))
        .collect();
    // An image has a name per build of the same content: all of them stay while one is needed.
    let needed: BTreeSet<String> = (keep.iter().map(|k| hex(k)))
        .chain(used.lines().map(hex))
        .chain(lines.iter().filter_map(|(id, name)| {
            let name = name.trim_start_matches("localhost/");
            keep.contains(name).then(|| id.clone())
        }))
        .collect();
    lines
        .into_iter()
        .filter(|(id, name)| name.starts_with("localhost/apps/") && !needed.contains(id))
        .map(|(_, name)| name)
        .collect()
}

/// `podman load` of a peer's archive.
async fn load_image(mut stream: ImageStream) -> Result<()> {
    let failed = |e: std::io::Error| AgentError::Runtime(format!("podman load: {e}"));
    let mut child = Command::new("podman")
        .args(["load", "--quiet"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(failed)?;
    if let Some(mut stdin) = child.stdin.take() {
        tokio::io::copy(&mut stream, &mut stdin)
            .await
            .map_err(failed)?;
        stdin.shutdown().await.map_err(failed)?;
    }
    let status = child.wait().await.map_err(failed)?;
    if status.success() {
        return Ok(());
    }
    Err(AgentError::Runtime(format!("podman load {status}")))
}

/// `12.5%` → 12.5.
fn parse_pct(s: &str) -> f64 {
    s.trim().trim_end_matches('%').parse().unwrap_or(0.0)
}

/// `180.2MB / 512MB` → 180 (MiB, roughly: podman prints SI units).
fn parse_mem_mb(s: &str) -> u64 {
    let used = s.split('/').next().unwrap_or("").trim();
    let split = used
        .find(|c: char| c.is_ascii_alphabetic())
        .unwrap_or(used.len());
    let (num, unit) = used.split_at(split);
    let n: f64 = num.trim().parse().unwrap_or(0.0);
    let mb = match unit.trim().to_ascii_lowercase().as_str() {
        "b" => n / 1_000_000.0,
        "kb" | "kib" => n / 1000.0,
        "gb" | "gib" => n * 1000.0,
        _ => n,
    };
    // Rounded and clamped at 0 before the cast: memory is never negative.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let out = mb.max(0.0).round() as u64;
    out
}

/// One `podman stats` line `name|cpu|mem` → (instance, stats).
fn parse_stats_line(line: &str) -> Option<(String, Stats)> {
    let mut parts = line.split('|');
    let name = parts.next()?.trim();
    let id = name.strip_prefix("blok-")?;
    let cpu = parse_pct(parts.next()?);
    let mem = parse_mem_mb(parts.next()?);
    Some((
        id.to_owned(),
        Stats {
            cpu_pct: cpu,
            mem_mb: mem,
        },
    ))
}

/// Whether two units run the same container, wherever its output goes.
fn same_run(a: &str, b: &str) -> bool {
    let run = |text: &str| -> Vec<String> {
        text.lines()
            .filter(|l| !l.starts_with(LOG_ARGS))
            .map(str::to_owned)
            .collect()
    };
    run(a) == run(b)
}

/// A `podman logs --timestamps` line → (at, text).
fn split_timestamp(line: &str) -> (String, String) {
    match line.split_once(' ') {
        Some((at, text)) if at.contains('T') => (at.to_owned(), text.to_owned()),
        _ => (super::now_rfc3339(), line.to_owned()),
    }
}

#[async_trait]
impl Runtime for PodmanRuntime {
    async fn start(&self, spec: &InstanceSpec, bind: &str, env_file: Option<&Path>) -> Result<()> {
        check_id("instance", &spec.id)?;
        check_id("app", &spec.app)?;
        let env = env_file
            .map(|p| p.to_string_lossy().into_owned())
            .ok_or_else(|| AgentError::Invalid("a Podman instance needs its env file".into()))?;
        let spec = &InstanceSpec {
            image: self.ensure_image(&spec.image).await?,
            ..spec.clone()
        };
        let unit = self.unit(spec, bind, &env)?;
        let path = self.unit_file(&spec.id);
        // The same unit, active: nothing to do (an agent restart must not restart instances). One that an
        // older agent started keeps its output where it was until its app's next deploy.
        if std::fs::read_to_string(&path).is_ok_and(|old| same_run(&old, &unit))
            && self.is_running(&spec.id).await?
        {
            return Ok(());
        }
        ensure_id_ranges()?;
        create_network(spec.port).await?;
        crate::fsutil::private_dir(&self.live.join(&spec.app))?;
        if spec.sleep.is_some() {
            self.home(&spec.id).prepare()?;
        }
        crate::fsutil::write_atomic(&path, unit.as_bytes(), 0o644)?;
        run(&["systemctl", "daemon-reload"]).await?;
        run(&["systemctl", "restart", &unit_name(&spec.id)]).await?;
        Ok(())
    }

    async fn stop(&self, instance: &str) -> Result<()> {
        check_id("instance", instance)?;
        // `systemctl stop` sends SIGTERM to the container and waits TimeoutStopSec.
        let _ = run(&["systemctl", "stop", &unit_name(instance)]).await;
        match std::fs::remove_file(self.unit_file(instance)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        run(&["systemctl", "daemon-reload"]).await?;
        self.home(instance).remove()
    }

    async fn can_freeze(&self) -> bool {
        Path::new(RUNSC).is_file()
    }

    fn sleeper_address(&self, spec: &InstanceSpec) -> String {
        format!("{}:{}", app_address(spec.port), spec.port)
    }

    async fn may_sleep(&self, instance: &str) -> bool {
        self.home(instance).runtime().is_file()
    }

    async fn freeze(&self, instance: &str, frozen: &Frozen) -> Result<()> {
        check_id("instance", instance)?;
        let name = format!("blok-{instance}");
        let format = "--format={{.Id}}";
        let id = run(&["podman", "container", "inspect", format, &name]).await?;
        self.home(instance).checkpoint(id.trim(), frozen).await?;
        // Its container ended; this waits until Podman took its network down.
        run(&["systemctl", "stop", &unit_name(instance)]).await?;
        Ok(())
    }

    async fn restore(&self, instance: &str) -> Result<()> {
        check_id("instance", instance)?;
        run(&["systemctl", "start", &unit_name(instance)]).await?;
        // All of it is in memory again.
        self.home(instance).discard()
    }

    async fn restart(&self, instance: &str) -> Result<()> {
        check_id("instance", instance)?;
        self.home(instance).discard()?;
        run(&["systemctl", "restart", &unit_name(instance)]).await?;
        Ok(())
    }

    async fn frozen(&self, instance: &str) -> Option<Frozen> {
        self.home(instance).frozen()
    }

    async fn list(&self) -> Result<Vec<String>> {
        let entries = match std::fs::read_dir(&self.unit_dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        Ok(entries
            .filter_map(std::result::Result::ok)
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                let id = name.strip_prefix("blok-")?.strip_suffix(".container")?;
                crate::valid_id(id).then(|| id.to_owned())
            })
            .collect())
    }

    async fn is_running(&self, instance: &str) -> Result<bool> {
        check_id("instance", instance)?;
        let args = ["systemctl", "is-active", &unit_name(instance)];
        let out = output(&args).await?;
        match active(&String::from_utf8_lossy(&out.stdout)) {
            Some(running) => Ok(running),
            None => Err(failed(&args, &out)),
        }
    }

    async fn stats(&self) -> HashMap<String, Stats> {
        let format = "{{.Name}}|{{.CPUPerc}}|{{.MemUsage}}";
        run(&["podman", "stats", "--no-stream", "--format", format])
            .await
            .map(|out| out.lines().filter_map(parse_stats_line).collect())
            .unwrap_or_default()
    }

    async fn logs(&self, instance: &str, tail: u32) -> Result<Vec<LogLine>> {
        check_id("instance", instance)?;
        if self.may_sleep(instance).await {
            return self.home(instance).logs(self.live_of(instance), tail);
        }
        let name = format!("blok-{instance}");
        let tail = tail.to_string();
        let out = Command::new("podman")
            .args(["logs", "--timestamps", "--tail", &tail, &name])
            .stdin(Stdio::null())
            .output()
            .await
            .map_err(|e| AgentError::Runtime(format!("podman logs: {e}")))?;
        let mut lines = Vec::new();
        for (stream, bytes) in [("stdout", &out.stdout), ("stderr", &out.stderr)] {
            for line in String::from_utf8_lossy(bytes).lines() {
                let (at, text) = split_timestamp(line);
                lines.push(LogLine {
                    at,
                    stream: stream.to_owned(),
                    text,
                });
            }
        }
        lines.sort_by(|a, b| a.at.cmp(&b.at));
        Ok(lines)
    }

    async fn build(&self, dir: &Path, image: &str) -> Result<String> {
        let iid = dir.join(".blok-agent.iid");
        let dir_s = dir.to_string_lossy();
        let iid_s = iid.to_string_lossy();
        run(&[
            "podman",
            "build",
            "--pull=newer",
            "--iidfile",
            &iid_s,
            "-t",
            image,
            &dir_s,
        ])
        .await?;
        let id = std::fs::read_to_string(&iid)?.trim().to_owned();
        Ok(if id.starts_with("sha256:") {
            id
        } else {
            format!("sha256:{id}")
        })
    }

    async fn save_image(&self, digest: &str) -> Result<ImageStream> {
        let mut child = Command::new("podman")
            .args(["save", digest])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| AgentError::Runtime(format!("podman save: {e}")))?;
        let out = child
            .stdout
            .take()
            .ok_or_else(|| AgentError::Runtime("podman save: no stdout".into()))?;
        tokio::spawn(async move {
            let _ = child.wait().await;
        });
        Ok(Box::new(out))
    }

    async fn remove_images(&self, keep: &BTreeSet<String>) -> Result<()> {
        let format = "{{.ID}} {{.Repository}}:{{.Tag}}";
        let images = run(&["podman", "images", "--no-trunc", "--format", format]).await?;
        let used = "{{.ImageID}}";
        let used = run(&["podman", "ps", "--all", "--no-trunc", "--format", used]).await?;
        for name in unused_images(&images, &used, keep) {
            note(&format!("deleting the image {name}: no release needs it"));
            run(&["podman", "rmi", name]).await?;
        }
        // What a build leaves without a name. A week keeps the layers the next builds reuse.
        let old = "until=168h";
        run(&["podman", "image", "prune", "--force", "--filter", old]).await?;
        Ok(())
    }

    async fn start_job(&self, job: &JobSpec, env_file: &Path) -> Result<()> {
        check_id("job", &job.id)?;
        let image = self.ensure_image(&job.image).await?;
        let args = job_args(job, &image, &env_file.to_string_lossy()).map_err(render_err)?;
        ensure_id_ranges()?;
        create_job_network(&format!("blok-{}", job.id)).await?;
        let args: Vec<&str> = std::iter::once("podman")
            .chain(args.iter().map(String::as_str))
            .collect();
        let started = run(&args).await;
        // Without a container nothing would remove its network later.
        if started.is_err() && self.job(&job.id).await?.is_none() {
            self.remove_job(&job.id).await?;
        }
        started.map(drop)
    }

    async fn job(&self, id: &str) -> Result<Option<JobRun>> {
        check_id("job", id)?;
        let name = format!("blok-{id}");
        if run(&["podman", "container", "exists", &name])
            .await
            .is_err()
        {
            return Ok(None);
        }
        let format = "{{.State.Status}}|{{.State.ExitCode}}|{{.State.FinishedAt}}";
        let out = run(&["podman", "container", "inspect", "--format", format, &name]).await?;
        parse_job_state(&out)
            .map(Some)
            .ok_or_else(|| AgentError::Runtime(format!("podman inspect {name}: {out:?}")))
    }

    async fn cap_job_disk(&self, id: &str, time: Duration) -> Result<bool> {
        check_id("job", id)?;
        let name = format!("blok-{id}");
        let format = "{{index .GraphDriver.Data \"UpperDir\"}}";
        let out = run(&["podman", "container", "inspect", "--format", format, &name]).await?;
        let dir = PathBuf::from(out.trim());
        if !dir.is_absolute() {
            return Err(AgentError::Runtime(format!(
                "podman inspect {name}: no UpperDir, so its disk use is unknown"
            )));
        }
        if !grows_over(dir, time).await? {
            return Ok(false);
        }
        run(&["podman", "kill", &name]).await?;
        Ok(true)
    }

    async fn list_jobs(&self) -> Result<Vec<String>> {
        let format = "{{index .Labels \"blok.job\"}}";
        let args = ["podman", "ps", "--all", "--filter", "label=blok.job"];
        let out = run(&[&args[..], &["--format", format]].concat()).await?;
        Ok(out
            .lines()
            .map(str::trim)
            .filter(|id| crate::valid_id(id))
            .map(str::to_owned)
            .collect())
    }

    async fn remove_job(&self, id: &str) -> Result<()> {
        check_id("job", id)?;
        let name = format!("blok-{id}");
        run(&["podman", "rm", "--force", "--ignore", "--time", "10", &name]).await?;
        if network_exists(&name).await {
            run(&["podman", "network", "rm", &name]).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_podman_stats() {
        let (id, s) = parse_stats_line("blok-ins_9f2|12.50%|180.2MB / 512MB").unwrap_or_default();
        assert_eq!(id, "ins_9f2");
        assert!((s.cpu_pct - 12.5).abs() < f64::EPSILON);
        assert_eq!(s.mem_mb, 180);
        assert!(parse_stats_line("other|1%|1MB / 2MB").is_none());
        assert_eq!(parse_mem_mb("1.5GB / 4GB"), 1500);
    }

    #[test]
    fn a_systemd_that_does_not_answer_is_not_a_stopped_instance() {
        assert_eq!(active("active\n"), Some(true));
        assert_eq!(active("inactive\n"), Some(false));
        assert_eq!(active("failed\n"), Some(false));
        assert_eq!(active("activating\n"), Some(false));
        // `Failed to get load state of blok-ins_1.service: Connection reset by peer`, on stderr.
        assert_eq!(active(""), None);
    }

    #[test]
    fn reads_the_digest_of_a_reference() {
        let id = format!("sha256:{}", "a".repeat(64));
        assert_eq!(digest_of(&format!("apps/shop@{id}")), Some(id.as_str()));
        assert_eq!(digest_of("apps/shop:rel_1"), None);
        assert_eq!(digest_of("apps/shop@sha256:short"), None);
    }

    #[tokio::test]
    #[ignore = "needs root and Podman"]
    async fn a_prune_leaves_an_image_a_peer_gave() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let tar = tmp.path().join("empty.tar");
        // One of its own each run, so nothing else names it.
        std::fs::write(
            tmp.path().join("id"),
            tmp.path().to_string_lossy().as_bytes(),
        )?;
        let (tar, dir) = (tar.to_string_lossy(), tmp.path().to_string_lossy());
        run(&["tar", "-cf", &tar, "-C", &dir, "id"]).await?;
        let out = run(&["podman", "import", "--quiet", &tar]).await?;
        let hex = out.trim().trim_start_matches("sha256:").to_owned();
        let image = format!("apps/prune-test@sha256:{hex}");
        PodmanRuntime::default().ensure_image(&image).await?;
        run(&["podman", "image", "prune", "--force"]).await?;
        let kept = exists(&format!("sha256:{hex}")).await;
        run(&["podman", "rmi", "--force", &hex]).await.ok();
        assert!(kept, "the prune deleted it");
        Ok(())
    }

    #[test]
    fn only_app_images_nothing_needs_are_deleted() {
        let images = "sha256:aa localhost/apps/shop:rel_1\nsha256:bb localhost/apps/shop:rel_2\n\
            sha256:bb localhost/apps/shop:bb\nsha256:cc localhost/apps/shop:rel_3\n\
            sha256:dd localhost/apps/api:rel_9\nsha256:ee ghcr.io/well-prado/blokctl:1\n\
            sha256:ff <none>:<none>\n";
        let keep = ["sha256:cc", "apps/api:rel_9"].map(str::to_owned).into();
        assert_eq!(
            unused_images(images, "aa\n", &keep),
            ["localhost/apps/shop:rel_2", "localhost/apps/shop:bb"]
        );
    }

    #[tokio::test]
    #[ignore = "needs root and Podman"]
    async fn an_image_no_release_needs_is_deleted() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().to_string_lossy();
        let mut ids = Vec::new();
        for name in ["old", "kept"] {
            std::fs::write(tmp.path().join("id"), format!("{dir} {name}"))?;
            let tar = tmp.path().join("one.tar").to_string_lossy().into_owned();
            run(&["tar", "-cf", &tar, "-C", &dir, "id"]).await?;
            let image = format!("localhost/apps/remove-test:{name}");
            let id = run(&["podman", "import", "--quiet", &tar, &image]).await?;
            ids.push(format!(
                "sha256:{}",
                id.trim().trim_start_matches("sha256:")
            ));
        }
        let keep = BTreeSet::from([ids[1].clone()]);
        PodmanRuntime::default().remove_images(&keep).await?;
        let left = (exists(&ids[0]).await, exists(&ids[1]).await);
        run(&["podman", "rmi", "--force", &ids[1]]).await.ok();
        assert_eq!(left, (false, true));
        Ok(())
    }

    #[test]
    fn a_copied_image_is_named_after_its_reference() {
        let hex = "a".repeat(64);
        assert_eq!(
            kept_name(&format!("apps/shop@sha256:{hex}")),
            Some(format!("apps/shop:{hex}"))
        );
        assert_eq!(kept_name("apps/shop:rel_1"), None);
    }

    #[test]
    fn only_an_image_of_a_registry_is_pulled() {
        assert!(names_registry("registry.example/apps/shop@sha256:4f"));
        assert!(names_registry("localhost:5000/shop:1"));
        assert!(!names_registry("apps/shop@sha256:4f"));
        assert!(!names_registry("shop:1"));
    }

    #[test]
    fn the_id_range_is_added_once() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("subuid");
        std::fs::write(&file, "azureuser:100000:65536")?;
        ensure_id_range(&file)?;
        ensure_id_range(&file)?;
        assert_eq!(
            std::fs::read_to_string(&file)?,
            "azureuser:100000:65536\ncontainers:2147483647:2147483648\n"
        );
        Ok(())
    }

    #[test]
    fn counts_the_disk_a_job_uses() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let deep = tmp.path().join("a/b");
        std::fs::create_dir_all(&deep)?;
        for name in ["one", "two"] {
            std::fs::write(deep.join(name), vec![1_u8; 1 << 20])?;
        }
        // A link out of the container's disk, and one back up, count as themselves only.
        std::os::unix::fs::symlink("/", deep.join("root"))?;
        std::os::unix::fs::symlink("..", deep.join("up"))?;
        assert!(!is_over(tmp.path(), 3 << 20, 6));
        assert!(is_over(tmp.path(), 1 << 20, 6), "two files over it");
        assert!(is_over(tmp.path(), 3 << 20, 5), "one entry too many");
        assert!(!is_over(&tmp.path().join("gone"), 0, 0));
        Ok(())
    }

    #[test]
    fn a_job_without_an_end_is_lost() {
        let at = "2026-12-21 23:00:00.1 +0000 UTC";
        assert_eq!(
            parse_job_state("running|0|0001-01-01"),
            Some(JobRun::Running)
        );
        assert_eq!(
            parse_job_state(&format!("exited|3|{at}\n")),
            Some(JobRun::Exited(3))
        );
        assert_eq!(parse_job_state("exited|0|0001-01-01"), Some(JobRun::Lost));
        assert_eq!(parse_job_state("created|0|0001-01-01"), Some(JobRun::Lost));
        assert_eq!(parse_job_state(""), None);
    }

    #[test]
    fn a_unit_that_only_logs_elsewhere_is_not_restarted() {
        let unit = |log: &str, cpu: &str| format!("[Container]\n{log}PodmanArgs=--cpus={cpu}\n");
        let new = unit(&format!("{LOG_ARGS} --log-opt=path=/l/a.log\n"), "1");
        assert!(same_run(&unit("", "1"), &new));
        assert!(!same_run(&unit("", "2"), &new));
    }

    #[test]
    fn splits_log_timestamps() {
        let (at, text) = split_timestamp("2026-12-21T14:00:00.1Z hello world");
        assert_eq!(at, "2026-12-21T14:00:00.1Z");
        assert_eq!(text, "hello world");
    }
}
