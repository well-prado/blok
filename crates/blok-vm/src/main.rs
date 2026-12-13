//! `blok-vm`: runs one command inside a libkrun microVM, and becomes that VM (ADR 0026).
//!
//! ```text
//! blok-vm --libkrun <lib> --root <dir> --share <dir> [--cpus <n>] [--ram <mib>]
//!         [--bind <src>=<dst>]... [--cwd <dir>] -- <program> [args...]
//! ```
//!
//! `--share` is mounted at the same path inside the VM, and each `--bind` mounts `<src>` over `<dst>`
//! there. This process's stdin and stdout are the command's; it exits when the command does.

mod krun;
mod script;

use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "usage: blok-vm --libkrun <lib> --root <dir> --share <dir> [--cpus <n>] \
                     [--ram <mib>] [--bind <src>=<dst>]... [--cwd <dir>] -- <program> [args...]";

#[derive(Debug)]
struct Args {
    libkrun: PathBuf,
    root: PathBuf,
    share: String,
    cpus: u8,
    ram_mib: u32,
    binds: Vec<(String, String)>,
    cwd: Option<String>,
    command: Vec<String>,
}

fn main() -> ExitCode {
    match parse(std::env::args().skip(1)).and_then(|args| run(&args)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("blok-vm: {err}");
            ExitCode::from(2)
        }
    }
}

fn run(args: &Args) -> Result<(), String> {
    krun::find_firmware_beside_libkrun(args)?;
    let start = script::write(args, std::env::vars())?;
    krun::enter(args, &start)
}

fn parse(mut raw: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut args = Args {
        libkrun: PathBuf::new(),
        root: PathBuf::new(),
        share: String::new(),
        cpus: 1,
        ram_mib: 512,
        binds: Vec::new(),
        cwd: None,
        command: Vec::new(),
    };
    while let Some(flag) = raw.next() {
        if flag == "--" {
            args.command = raw.collect();
            break;
        }
        let value = raw.next().ok_or_else(|| format!("{flag} needs a value"))?;
        match flag.as_str() {
            "--libkrun" => args.libkrun = value.into(),
            "--root" => args.root = value.into(),
            "--share" => args.share = value,
            "--cpus" => args.cpus = value.parse().map_err(|_| format!("--cpus {value}"))?,
            "--ram" => args.ram_mib = value.parse().map_err(|_| format!("--ram {value}"))?,
            "--bind" => {
                let (src, dst) = value
                    .split_once('=')
                    .ok_or_else(|| format!("--bind takes <src>=<dst>, not {value}"))?;
                args.binds.push((src.to_owned(), dst.to_owned()));
            }
            "--cwd" => args.cwd = Some(value),
            _ => return Err(format!("unknown flag {flag}\n{USAGE}")),
        }
    }
    let missing = args.libkrun.as_os_str().is_empty()
        || args.root.as_os_str().is_empty()
        || args.share.is_empty()
        || args.command.is_empty();
    if missing {
        return Err(USAGE.to_owned());
    }
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::parse;

    fn args(raw: &[&str]) -> Result<super::Args, String> {
        parse(raw.iter().map(|s| (*s).to_owned()))
    }

    #[test]
    fn flags_before_the_dashes_and_the_command_after() {
        let parsed = args(&[
            "--libkrun",
            "/lib/libkrun.so",
            "--root",
            "/r",
            "--share",
            "/p",
            "--cpus",
            "2",
            "--bind",
            "/p/.blok/vm/node_modules=/p/node_modules",
            "--",
            "node",
            "-e",
            "1",
        ])
        .unwrap();
        assert_eq!(parsed.cpus, 2);
        assert_eq!(parsed.ram_mib, 512);
        assert_eq!(
            parsed.binds,
            [(
                "/p/.blok/vm/node_modules".to_owned(),
                "/p/node_modules".to_owned()
            )]
        );
        assert_eq!(parsed.command, ["node", "-e", "1"]);
    }

    #[test]
    fn a_command_and_the_three_paths_are_required() {
        assert!(args(&["--libkrun", "/l", "--root", "/r", "--share", "/p"]).is_err());
        assert!(args(&["--root", "/r", "--share", "/p", "--", "node"]).is_err());
        assert!(
            args(&[
                "--libkrun",
                "/l",
                "--root",
                "/r",
                "--share",
                "/p",
                "--cpus",
                "x"
            ])
            .is_err()
        );
    }
}
