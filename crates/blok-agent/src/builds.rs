//! Image builds on a builder host: clone the git ref into a scratch folder, run
//! `blokctl deploy init` there when the project has no `Dockerfile`, build with the runtime and
//! report the digest. One build runs at a time; the rest wait `queued`.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, PoisonError};

use blok_cloud_core::types::{BuildSpec, BuildState, BuildStatus, GitSource};
use tokio::sync::Semaphore;

use crate::control::{Control, GitAuth};
use crate::runtime::{Runtime, podman_run as run};
use crate::{AgentError, Result, check_id};

const LOG_TAIL: usize = 2000;

/// Runs the builds of the config and keeps their status for the inventory.
pub struct Builder {
    runtime: Arc<dyn Runtime>,
    control: Arc<dyn Control>,
    work_dir: PathBuf,
    blokctl: PathBuf,
    statuses: Arc<StdMutex<BTreeMap<String, BuildStatus>>>,
    one_at_a_time: Arc<Semaphore>,
}

impl std::fmt::Debug for Builder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Builder")
            .field("work_dir", &self.work_dir)
            .finish_non_exhaustive()
    }
}

impl Builder {
    /// `blokctl` is the binary that runs `deploy init` (the agent's own executable on a host).
    pub fn new(
        runtime: Arc<dyn Runtime>,
        control: Arc<dyn Control>,
        work_dir: impl Into<PathBuf>,
        blokctl: PathBuf,
    ) -> Self {
        Self {
            runtime,
            control,
            work_dir: work_dir.into(),
            blokctl,
            statuses: Arc::new(StdMutex::new(BTreeMap::new())),
            one_at_a_time: Arc::new(Semaphore::new(1)),
        }
    }

    /// Starts the builds not seen yet; forgets the ones the config no longer lists.
    pub fn sync(self: &Arc<Self>, specs: &[BuildSpec]) {
        let mut statuses = self.statuses.lock().unwrap_or_else(PoisonError::into_inner);
        statuses.retain(|id, _| specs.iter().any(|s| &s.id == id));
        for spec in specs {
            if statuses.contains_key(&spec.id) {
                continue;
            }
            statuses.insert(spec.id.clone(), status(&spec.id, BuildState::Queued));
            let this = Arc::clone(self);
            let spec = spec.clone();
            tokio::spawn(async move { this.run_one(spec).await });
        }
    }

    /// The inventory's builds.
    pub fn statuses(&self) -> Vec<BuildStatus> {
        let statuses = self.statuses.lock().unwrap_or_else(PoisonError::into_inner);
        statuses.values().cloned().collect()
    }

    fn set(&self, id: &str, f: impl FnOnce(&mut BuildStatus)) {
        let mut statuses = self.statuses.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(s) = statuses.get_mut(id) {
            f(s);
        }
    }

    async fn run_one(self: Arc<Self>, spec: BuildSpec) {
        let Ok(_permit) = self.one_at_a_time.acquire().await else {
            return;
        };
        self.set(&spec.id, |s| s.state = BuildState::Running);
        let scratch = self.work_dir.join(&spec.id);
        let result = self.build(&spec, &scratch).await;
        let _ = std::fs::remove_dir_all(&scratch);
        self.set(&spec.id, |s| match result {
            Ok((digest, log)) => {
                s.state = BuildState::Succeeded;
                s.digest = Some(digest);
                s.log_tail = Some(tail(&log));
            }
            Err(e) => {
                s.state = BuildState::Failed;
                s.error = Some(e.to_string());
            }
        });
    }

    async fn build(&self, spec: &BuildSpec, scratch: &Path) -> Result<(String, String)> {
        check_id("build", &spec.id)?;
        let context = checked_subpath(scratch, &spec.git.path)?;
        let _ = std::fs::remove_dir_all(scratch);
        std::fs::create_dir_all(scratch)?;
        let dir = scratch.to_string_lossy().into_owned();
        let mut log = String::new();
        if spec.git.url.starts_with('-') || spec.git.git_ref.starts_with('-') {
            return Err(AgentError::Invalid(
                "a git url or ref cannot start with '-'".into(),
            ));
        }
        run(&["git", "init", "--quiet", &dir]).await?;
        let auth = if spec.git.auth {
            self.control.git_auth(&spec.id).await?
        } else {
            GitAuth::default()
        };
        fetch(&dir, &spec.git, &auth).await?;
        run(&["git", "-C", &dir, "checkout", "--quiet", "FETCH_HEAD"]).await?;
        let _ = writeln!(log, "checked out {} at {}", spec.git.url, spec.git.git_ref);
        if !context.join("Dockerfile").exists() {
            let blokctl = self.blokctl.to_string_lossy();
            let ctx = context.to_string_lossy();
            let out = run(&[
                &blokctl, "--cwd", &ctx, "deploy", "init", "--target", "cloudrun",
            ])
            .await?;
            log.push_str(&out);
        }
        self.set(&spec.id, |s| s.log_tail = Some(tail(&log)));
        let digest = self.runtime.build(&context, &spec.image).await?;
        let _ = writeln!(log, "built {} as {digest}", spec.image);
        Ok((digest, log))
    }
}

/// The authorities the host trusts, in PEM, where its distribution keeps them. `GIT_SSL_CAINFO` takes
/// their place, and a server that moves to a public certificate has to go on working.
fn public_authorities() -> String {
    const FILES: [&str; 3] = [
        "/etc/ssl/certs/ca-certificates.crt",
        "/etc/pki/tls/certs/ca-bundle.crt",
        "/etc/ssl/ca-bundle.pem",
    ];
    let found = FILES.iter().find_map(|f| std::fs::read_to_string(f).ok());
    found.map_or_else(String::new, |pem| pem.trim_end().to_owned() + "\n")
}

/// `git fetch` of the ref. The header goes in git's environment, which other users of the host
/// cannot read, and never in its arguments, the log or the checkout's config. A server's own
/// authority is trusted for this fetch alone, beside the public ones.
async fn fetch(dir: &str, git: &GitSource, auth: &GitAuth) -> Result<()> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.args(["-C", dir, "fetch", "--quiet", "--depth", "1", "--"])
        .args([&git.url, &git.git_ref])
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null());
    // Empty: the GitHub App does not reach the repository, so it has to be public.
    if !auth.header.is_empty() {
        cmd.env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", format!("http.{}.extraHeader", git.url))
            .env("GIT_CONFIG_VALUE_0", &auth.header);
    }
    // In the environment, which wins over whatever the host set there.
    if let Some(ca) = &auth.ca {
        let file = Path::new(dir).join(".git/blok-ca.pem");
        std::fs::write(&file, public_authorities() + ca)?;
        cmd.env("GIT_SSL_CAINFO", file);
    }
    let failed = |why: String| AgentError::Runtime(format!("git fetch {}: {why}", git.url));
    let out = cmd.output().await.map_err(|e| failed(e.to_string()))?;
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    Err(failed(tail(err.trim())))
}

fn status(id: &str, state: BuildState) -> BuildStatus {
    BuildStatus {
        id: id.to_owned(),
        state,
        digest: None,
        log_tail: None,
        error: None,
    }
}

fn tail(log: &str) -> String {
    let start = log.len().saturating_sub(LOG_TAIL);
    let start = (start..log.len())
        .find(|i| log.is_char_boundary(*i))
        .unwrap_or(log.len());
    log[start..].to_owned()
}

/// `root/path` when `path` stays inside `root` (no `..`, not absolute).
pub fn checked_subpath(root: &Path, path: &str) -> Result<PathBuf> {
    let rel = Path::new(path);
    let ok = rel
        .components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
    if ok {
        Ok(root.join(rel))
    } else {
        Err(AgentError::Invalid(format!(
            "build path {path:?} leaves the checkout"
        )))
    }
}
