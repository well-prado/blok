//! [`ProcessRuntime`]: one local process per instance, from a command template. `{port}`, `{id}`,
//! `{app}`, `{release}`, `{image}` and `{bind}` in the template are replaced; the env file's
//! variables and `PORT` are set. Output is kept in memory for log requests.

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use blok_cloud_core::types::{InstanceSpec, JobSpec};
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;

use super::{Frozen, ImageStream, JobRun, Runtime, Stats, now_rfc3339, parse_env_file};
use crate::control::LogLine;
use crate::history::live_file;
use crate::{AgentError, Result, check_id};

const LOG_LINES: usize = 2000;

/// The arguments of [`Runtime::start`].
type Start = (InstanceSpec, String, Option<PathBuf>);
type LogBuf = Arc<StdMutex<VecDeque<LogLine>>>;

#[derive(Debug)]
struct Proc {
    child: Child,
    logs: LogBuf,
    readers: Vec<tokio::task::JoinHandle<()>>,
    frozen: Option<Frozen>,
}

impl Proc {
    fn signal(&self, signal: Signal) -> Result<()> {
        let pid = self.child.id().and_then(|p| i32::try_from(p).ok());
        let pid = pid.ok_or_else(|| AgentError::Runtime("the process ended".into()))?;
        kill(Pid::from_raw(pid), signal).map_err(|e| AgentError::Runtime(e.to_string()))
    }
}

/// The port of an instance that may sleep: its own is the gate's.
fn inner_port(port: u16) -> u16 {
    if port < 45_000 {
        port + 20_000
    } else {
        port - 20_000
    }
}

/// Runs each instance as a local process. One that sleeps is stopped with `SIGSTOP`: it uses no CPU,
/// and keeps its memory.
#[derive(Debug)]
pub struct ProcessRuntime {
    command: Vec<String>,
    workdir: PathBuf,
    live: Option<PathBuf>,
    stop_timeout: Duration,
    procs: Mutex<HashMap<String, Proc>>,
    /// How each instance that may sleep was started, to start it again.
    started: Mutex<HashMap<String, Start>>,
    exited_logs: Mutex<HashMap<String, LogBuf>>,
    jobs: Mutex<HashMap<String, (Proc, tokio::time::Instant)>>,
}

impl ProcessRuntime {
    /// `command[0]` is the program; the rest are its arguments (with placeholders).
    pub fn new(command: Vec<String>, workdir: impl Into<PathBuf>) -> Result<Self> {
        if command.is_empty() {
            return Err(AgentError::Invalid(
                "the process runtime needs a command".into(),
            ));
        }
        Ok(Self {
            command,
            workdir: workdir.into(),
            live: None,
            stop_timeout: Duration::from_secs(30),
            procs: Mutex::default(),
            started: Mutex::default(),
            exited_logs: Mutex::new(HashMap::new()),
            jobs: Mutex::new(HashMap::new()),
        })
    }

    /// How long a stopped instance has after `SIGTERM` before `SIGKILL` (default 30 s).
    pub fn with_stop_timeout(mut self, timeout: Duration) -> Self {
        self.stop_timeout = timeout;
        self
    }

    /// Writes the instances' output under `live` too, as Podman does ([`crate::history`]).
    #[must_use]
    pub fn with_live(mut self, live: PathBuf) -> Self {
        self.live = Some(live);
        self
    }

    fn argv(&self, spec: &InstanceSpec, bind: &str) -> Vec<String> {
        self.command
            .iter()
            .map(|a| {
                a.replace("{port}", &spec.port.to_string())
                    .replace("{id}", &spec.id)
                    .replace("{app}", &spec.app)
                    .replace("{release}", &spec.release)
                    .replace("{image}", &spec.image)
                    .replace("{bind}", bind)
            })
            .collect()
    }

    fn spawn(&self, spec: &InstanceSpec, bind: &str, env_file: Option<&Path>) -> Result<Proc> {
        let inner;
        let spec = if spec.sleep.is_some() {
            inner = InstanceSpec {
                port: inner_port(spec.port),
                ..spec.clone()
            };
            &inner
        } else {
            spec
        };
        let argv = self.argv(spec, bind);
        let mut cmd = Command::new(&argv[0]);
        cmd.args(&argv[1..])
            .current_dir(&self.workdir)
            .env("PORT", spec.port.to_string())
            .env("BLOK_INSTANCE_ID", &spec.id);
        let live = match &self.live {
            Some(live) => {
                check_id("app", &spec.app)?;
                crate::fsutil::private_dir(&live.join(&spec.app))?;
                Some(LiveFile::open(live_file(live, &spec.app, &spec.id))?)
            }
            None => None,
        };
        launch(cmd, &argv[0], env_file, live)
    }

    async fn terminate(&self, mut proc: Proc) -> Result<()> {
        let _ = proc.signal(Signal::SIGTERM);
        if proc.frozen.is_some() {
            let _ = proc.signal(Signal::SIGCONT);
        }
        if tokio::time::timeout(self.stop_timeout, proc.child.wait())
            .await
            .is_err()
        {
            proc.child.kill().await?;
        }
        Ok(())
    }
}

/// Starts `cmd` with the env file's variables, its output collected.
fn launch(
    mut cmd: Command,
    name: &str,
    env_file: Option<&Path>,
    live: Option<LiveFile>,
) -> Result<Proc> {
    let live = live.map(|file| Arc::new(StdMutex::new(file)));
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(file) = env_file {
        for (k, v) in parse_env_file(&std::fs::read_to_string(file)?) {
            cmd.env(k, v);
        }
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| AgentError::Runtime(format!("{name}: {e}")))?;
    let logs: LogBuf = Arc::new(StdMutex::new(VecDeque::new()));
    let mut readers = Vec::new();
    if let Some(out) = child.stdout.take() {
        let logs = Arc::clone(&logs);
        readers.push(tokio::spawn(collect(out, "stdout", logs, live.clone())));
    }
    if let Some(err) = child.stderr.take() {
        let logs = Arc::clone(&logs);
        readers.push(tokio::spawn(collect(err, "stderr", logs, live)));
    }
    Ok(Proc {
        child,
        logs,
        readers,
        frozen: None,
    })
}

/// An instance's output in a file, as Podman's `k8s-file` driver writes it: full, it starts again.
#[derive(Debug)]
struct LiveFile {
    path: PathBuf,
    file: File,
    written: u64,
}

const LIVE_BYTES: u64 = 20 << 20;

impl LiveFile {
    fn open(path: PathBuf) -> Result<Self> {
        let file = File::options().create(true).append(true).open(&path)?;
        let written = file.metadata()?.len();
        Ok(Self {
            path,
            file,
            written,
        })
    }

    fn write(&mut self, stream: &str, text: &str) -> Result<()> {
        if self.written > LIVE_BYTES {
            std::fs::remove_file(&self.path)?;
            *self = Self::open(self.path.clone())?;
        }
        let line = format!("{} {stream} F {text}\n", now_rfc3339());
        self.written += u64::try_from(line.len()).unwrap_or(0);
        Ok(self.file.write_all(line.as_bytes())?)
    }
}

async fn collect(
    stream: impl tokio::io::AsyncRead + Unpin,
    name: &'static str,
    logs: LogBuf,
    live: Option<Arc<StdMutex<LiveFile>>>,
) {
    let mut lines = BufReader::new(stream).lines();
    while let Ok(Some(text)) = lines.next_line().await {
        if let Some(live) = &live {
            let mut live = live.lock().unwrap_or_else(PoisonError::into_inner);
            // The app goes on when the disk is full; only its history has a hole.
            let _ = live.write(name, &text);
        }
        let mut buf = logs.lock().unwrap_or_else(PoisonError::into_inner);
        if buf.len() == LOG_LINES {
            buf.pop_front();
        }
        buf.push_back(LogLine {
            at: now_rfc3339(),
            stream: name.to_owned(),
            text,
        });
    }
}

#[async_trait]
impl Runtime for ProcessRuntime {
    async fn start(&self, spec: &InstanceSpec, bind: &str, env_file: Option<&Path>) -> Result<()> {
        check_id("instance", &spec.id)?;
        let old = self.procs.lock().await.remove(&spec.id);
        if let Some(old) = old {
            self.terminate(old).await?;
        }
        let proc = self.spawn(spec, bind, env_file)?;
        self.procs.lock().await.insert(spec.id.clone(), proc);
        let start = (
            spec.clone(),
            bind.to_owned(),
            env_file.map(Path::to_path_buf),
        );
        self.started.lock().await.insert(spec.id.clone(), start);
        Ok(())
    }

    async fn stop(&self, instance: &str) -> Result<()> {
        self.started.lock().await.remove(instance);
        let proc = self.procs.lock().await.remove(instance);
        if let Some(proc) = proc {
            let logs = Arc::clone(&proc.logs);
            self.terminate(proc).await?;
            self.exited_logs
                .lock()
                .await
                .insert(instance.to_owned(), logs);
        }
        Ok(())
    }

    async fn can_freeze(&self) -> bool {
        true
    }

    fn sleeper_address(&self, spec: &InstanceSpec) -> String {
        format!("127.0.0.1:{}", inner_port(spec.port))
    }

    async fn may_sleep(&self, instance: &str) -> bool {
        let started = self.started.lock().await;
        started
            .get(instance)
            .is_some_and(|(spec, ..)| spec.sleep.is_some())
    }

    async fn freeze(&self, instance: &str, frozen: &Frozen) -> Result<()> {
        let mut procs = self.procs.lock().await;
        let proc = procs.get_mut(instance);
        let proc = proc.ok_or_else(|| AgentError::Runtime(format!("no process {instance}")))?;
        proc.signal(Signal::SIGSTOP)?;
        proc.frozen = Some(frozen.clone());
        Ok(())
    }

    async fn restore(&self, instance: &str) -> Result<()> {
        let mut procs = self.procs.lock().await;
        let proc = procs.get_mut(instance);
        let proc = proc.ok_or_else(|| AgentError::Runtime(format!("no process {instance}")))?;
        if proc.child.try_wait()?.is_some() {
            return Err(AgentError::Runtime(format!("{instance} died asleep")));
        }
        proc.signal(Signal::SIGCONT)?;
        proc.frozen = None;
        Ok(())
    }

    async fn restart(&self, instance: &str) -> Result<()> {
        let started = self.started.lock().await.get(instance).cloned();
        let started = started.ok_or_else(|| AgentError::Runtime(format!("no {instance}")))?;
        self.start(&started.0, &started.1, started.2.as_deref())
            .await
    }

    async fn frozen(&self, instance: &str) -> Option<Frozen> {
        self.procs.lock().await.get(instance)?.frozen.clone()
    }

    async fn list(&self) -> Result<Vec<String>> {
        Ok(self.procs.lock().await.keys().cloned().collect())
    }

    async fn is_running(&self, instance: &str) -> Result<bool> {
        let mut procs = self.procs.lock().await;
        let Some(proc) = procs.get_mut(instance) else {
            return Ok(false);
        };
        Ok(proc.child.try_wait()?.is_none())
    }

    async fn stats(&self) -> HashMap<String, Stats> {
        HashMap::new()
    }

    async fn logs(&self, instance: &str, tail: u32) -> Result<Vec<LogLine>> {
        let live = self
            .procs
            .lock()
            .await
            .get(instance)
            .map(|p| Arc::clone(&p.logs));
        let job = self
            .jobs
            .lock()
            .await
            .get(instance)
            .map(|(p, _)| Arc::clone(&p.logs));
        let buf = match live.or(job) {
            Some(logs) => logs,
            None => match self.exited_logs.lock().await.get(instance) {
                Some(l) => Arc::clone(l),
                None => return Ok(Vec::new()),
            },
        };
        let buf = buf.lock().unwrap_or_else(PoisonError::into_inner);
        let skip = buf
            .len()
            .saturating_sub(usize::try_from(tail).unwrap_or(usize::MAX));
        Ok(buf.iter().skip(skip).cloned().collect())
    }

    async fn build(&self, _dir: &Path, _image: &str) -> Result<String> {
        Err(AgentError::Runtime(
            "the process runtime does not build images; run the agent with --runtime podman".into(),
        ))
    }

    async fn save_image(&self, _digest: &str) -> Result<ImageStream> {
        Err(AgentError::Runtime(
            "the process runtime keeps no images".into(),
        ))
    }

    async fn start_job(&self, job: &JobSpec, env_file: &Path) -> Result<()> {
        check_id("job", &job.id)?;
        let (program, args) = job
            .argv
            .split_first()
            .ok_or_else(|| AgentError::Invalid("a job needs a command".into()))?;
        let mut cmd = Command::new(program);
        cmd.args(args).current_dir(&self.workdir);
        let proc = launch(cmd, program, Some(env_file), None)?;
        let until = tokio::time::Instant::now() + Duration::from_secs(u64::from(job.timeout_secs));
        self.jobs.lock().await.insert(job.id.clone(), (proc, until));
        Ok(())
    }

    async fn job(&self, id: &str) -> Result<Option<JobRun>> {
        let mut jobs = self.jobs.lock().await;
        let Some((proc, until)) = jobs.get_mut(id) else {
            return Ok(None);
        };
        let late = tokio::time::Instant::now() >= *until;
        if late {
            let _ = proc.child.start_kill();
        }
        // It ended once its output was read to the end too.
        let read = late
            || proc
                .readers
                .iter()
                .all(tokio::task::JoinHandle::is_finished);
        Ok(Some(match proc.child.try_wait()? {
            Some(status) if read => JobRun::Exited(status.code().unwrap_or(137)),
            _ => JobRun::Running,
        }))
    }

    async fn list_jobs(&self) -> Result<Vec<String>> {
        Ok(self.jobs.lock().await.keys().cloned().collect())
    }

    async fn remove_job(&self, id: &str) -> Result<()> {
        let job = self.jobs.lock().await.remove(id);
        match job {
            Some((proc, _)) => self.terminate(proc).await,
            None => Ok(()),
        }
    }
}
