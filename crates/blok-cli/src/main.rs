//! `blokctl` binary entry point (single error boundary, zero `process::exit()` in commands).
#![forbid(unsafe_code)]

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
