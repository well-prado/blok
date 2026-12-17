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

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let probe = SystemBinaryProbe::new();
    match execute_cli(cli, &cwd, &probe).await {
        Ok(output) => {
            print!("{output}");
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
