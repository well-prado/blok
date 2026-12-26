//! The one thread that starts worker processes.
//!
//! Linux ends a worker when the *thread* that started it ends (`die_with_host`), and no thread of
//! the async runtime is sure to last: one that runs `block_in_place` hands its place to another
//! and ends once idle, which killed the workers born on it with requests in flight (BLOK-391).
//! This thread lives as long as the process.

use std::io;
use std::sync::OnceLock;
use std::sync::mpsc::{Sender, channel};

use tokio::process::{Child, Command};
use tokio::runtime::Handle;
use tokio::sync::oneshot;

struct Launch {
    command: Command,
    runtime: Handle,
    started: oneshot::Sender<io::Result<Child>>,
}

static LAUNCHES: OnceLock<Sender<Launch>> = OnceLock::new();

/// Starts `command` on the thread that never ends; its pipes belong to the caller's runtime.
pub(super) async fn spawn(command: Command) -> io::Result<Child> {
    let (started, child) = oneshot::channel();
    let runtime = Handle::current();
    let gone = || io::Error::other("the thread that starts workers is gone");
    launches()?
        .send(Launch {
            command,
            runtime,
            started,
        })
        .map_err(|_| gone())?;
    child.await.map_err(|_| gone())?
}

fn launches() -> io::Result<&'static Sender<Launch>> {
    if let Some(launches) = LAUNCHES.get() {
        return Ok(launches);
    }
    let (launches, asked) = channel::<Launch>();
    std::thread::Builder::new()
        .name("blok-launcher".to_owned())
        .spawn(move || {
            for mut launch in asked {
                let _in_runtime = launch.runtime.enter();
                // A caller that left drops the child, which kills it (`kill_on_drop`).
                let _ = launch.started.send(launch.command.spawn());
            }
        })?;
    // Of two first callers one keeps its thread; the other's ends at once, having started nothing.
    Ok(LAUNCHES.get_or_init(|| launches))
}
