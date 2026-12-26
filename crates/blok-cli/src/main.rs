//! `blokctl` binary entry point (single error boundary, zero `process::exit()` in commands).
#![forbid(unsafe_code)]

/// `eprintln!` that hands stderr the whole line in one write. std's writes each format piece
/// apart (stderr is unbuffered), so container logs showed one line as several entries.
macro_rules! eprintln {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let line = format!("{}\n", format_args!($($arg)*));
        let _ = std::io::stderr().lock().write_all(line.as_bytes());
    }};
}

use std::process::ExitCode;

use blok_cli::{Cli, execute_cli};
use blok_triggers::SystemBinaryProbe;
use clap::Parser;

/// Many threads allocate at once while serving, and glibc's malloc spent a fifth of a request's CPU
/// waiting for its arenas (BLOK-257).
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// Stack of each runtime thread. A chain of sub-workflow calls keeps every level's futures on it
/// (BLOK-53); the engine stops a chain at `MAX_WORKFLOW_DEPTH`, and this leaves room to spare.
const THREAD_STACK_BYTES: usize = 8 << 20;

fn main() -> ExitCode {
    // Windows gives the main thread 1 MiB, which one command's futures can overflow.
    if cfg!(windows)
        && let Ok(main) = std::thread::Builder::new()
            .stack_size(THREAD_STACK_BYTES)
            .spawn(start)
    {
        return main.join().unwrap_or(ExitCode::FAILURE);
    }
    start()
}

fn start() -> ExitCode {
    match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_stack_size(THREAD_STACK_BYTES)
        .build()
    {
        Ok(runtime) => runtime.block_on(run()),
        Err(err) => {
            eprintln!("error [runtime]: {err}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> ExitCode {
    let cli = Cli::parse();
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let probe = SystemBinaryProbe::new();
    match execute_cli(cli, &cwd, &probe).await {
        Ok(output) => {
            // `print!` panics when the reader has what it wanted and left, as `| head` does.
            let mut stdout = std::io::stdout().lock();
            let _ = std::io::Write::write_all(&mut stdout, output.as_bytes());
            let _ = std::io::Write::flush(&mut stdout);
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error [{}]: {}", err.code, err.message);
            if let Some(extra) = &err.extra
                && let Some(hint) = &extra.remediation
            {
                eprintln!("hint: {hint}");
            }
            ExitCode::FAILURE
        }
    }
}
