//! [`ProcessRuntime`]: one local process per instance, from a command template. `{port}`, `{id}`,
//! `{app}`, `{release}`, `{image}` and `{bind}` in the template are replaced; the env file's
//! variables and `PORT` are set. Output is kept in memory for log requests.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use blok_cloud_core::types::InstanceSpec;
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;

use super::{ImageStream, Runtime, Stats, now_rfc3339, parse_env_file};
use crate::control::LogLine;
use crate::{AgentError, Result, check_id};

const LOG_LINES: usize = 2000;

type LogBuf = Arc<StdMutex<VecDeque<LogLine>>>;

#[derive(Debug)]
struct Proc {
    child: Child,
    logs: LogBuf,
}

/// Runs each instance as a local process.
#[derive(Debug)]
pub struct ProcessRuntime {
    command: Vec<String>,
    workdir: PathBuf,
    stop_timeout: Duration,
    procs: Mutex<HashMap<String, Proc>>,
    exited_logs: Mutex<HashMap<String, LogBuf>>,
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
            stop_timeout: Duration::from_secs(30),
            procs: Mutex::new(HashMap::new()),
            exited_logs: Mutex::new(HashMap::new()),
        })
    }

    /// How long a stopped instance has after `SIGTERM` before `SIGKILL` (default 30 s).
    pub fn with_stop_timeout(mut self, timeout: Duration) -> Self {
        self.stop_timeout = timeout;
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
        let argv = self.argv(spec, bind);
        let mut cmd = Command::new(&argv[0]);
        cmd.args(&argv[1..])
            .current_dir(&self.workdir)
            .env("PORT", spec.port.to_string())
            .env("BLOK_INSTANCE_ID", &spec.id)
            .stdin(Stdio::null())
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
            .map_err(|e| AgentError::Runtime(format!("{}: {e}", argv[0])))?;
        let logs: LogBuf = Arc::new(StdMutex::new(VecDeque::new()));
        if let Some(out) = child.stdout.take() {
            tokio::spawn(collect(out, "stdout", Arc::clone(&logs)));
        }
        if let Some(err) = child.stderr.take() {
            tokio::spawn(collect(err, "stderr", Arc::clone(&logs)));
        }
        Ok(Proc { child, logs })
    }

    async fn terminate(&self, mut proc: Proc) -> Result<()> {
        if let Some(pid) = proc.child.id().and_then(|p| i32::try_from(p).ok()) {
            let _ = kill(Pid::from_raw(pid), Signal::SIGTERM);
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

async fn collect(stream: impl tokio::io::AsyncRead + Unpin, name: &'static str, logs: LogBuf) {
    let mut lines = BufReader::new(stream).lines();
    while let Ok(Some(text)) = lines.next_line().await {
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
        Ok(())
    }

    async fn stop(&self, instance: &str) -> Result<()> {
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
        let buf = match self.procs.lock().await.get(instance) {
            Some(p) => Arc::clone(&p.logs),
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
}
