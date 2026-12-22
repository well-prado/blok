//! What handlers print (`console.log`, `print`, a panic's trace). It always goes to the host's
//! stderr; with a sink set (`blokctl obs add logging --backend blok`), each line goes there too,
//! so it can be searched. Without one, workers inherit the host's stderr and nothing is read.

use std::process::Stdio;
use std::sync::{Arc, PoisonError, RwLock};

use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, BufReader};
use tokio::process::Child;

/// Takes one printed line and the runtime id of the worker that printed it. It must not block.
pub type WorkerOutputSink = Arc<dyn Fn(&str, &str) + Send + Sync>;

/// One line of output is cut here, so a worker printing without a newline cannot fill the memory.
const MAX_OUTPUT_LINE: u64 = 64 * 1024;

// Stderr belongs to the process, so its sink does too.
static SINK: RwLock<Option<WorkerOutputSink>> = RwLock::new(None);

/// Sends every line workers started from now on print to `sink` as well (`None`: stderr only).
pub fn set_worker_output_sink(sink: Option<WorkerOutputSink>) {
    *SINK.write().unwrap_or_else(PoisonError::into_inner) = sink;
}

fn sink() -> Option<WorkerOutputSink> {
    SINK.read().unwrap_or_else(PoisonError::into_inner).clone()
}

/// A worker's stderr: read by [`forward_stderr`] when there is a sink, else the host's own.
pub(super) fn stderr() -> Stdio {
    if sink().is_some() {
        Stdio::piped()
    } else {
        Stdio::inherit()
    }
}

/// Copies a worker's piped stderr to the host's and to the sink until it closes.
pub(super) fn forward_stderr(child: &mut Child, runtime_id: &str) {
    let Some(stderr) = child.stderr.take() else {
        return;
    };
    let runtime_id = runtime_id.to_owned();
    tokio::spawn(async move {
        let mut reader = BufReader::new(stderr);
        let mut line = Vec::new();
        loop {
            line.clear();
            let read = (&mut reader)
                .take(MAX_OUTPUT_LINE)
                .read_until(b'\n', &mut line)
                .await;
            if !matches!(read, Ok(n) if n > 0) {
                return;
            }
            forward_user_output(&line, &runtime_id);
        }
    });
}

/// Writes user output to the host's stderr and gives its lines to the sink.
pub(super) fn forward_user_output(bytes: &[u8], runtime_id: &str) {
    if bytes.is_empty() {
        return;
    }
    write_stderr(bytes);
    if let Some(sink) = sink() {
        for line in String::from_utf8_lossy(bytes).lines() {
            if !line.trim().is_empty() {
                sink(runtime_id, line);
            }
        }
    }
}

fn write_stderr(bytes: &[u8]) {
    use std::io::Write as _;
    let mut err = std::io::stderr().lock();
    let _ = err.write_all(bytes);
    if bytes.last() != Some(&b'\n') {
        let _ = err.write_all(b"\n");
    }
    let _ = err.flush();
}
