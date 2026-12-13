//! The guest's start-up, as a script in the root filesystem. libkrun passes the guest's command line
//! through the kernel's, which is size-capped and breaks on quotes; a file carries any bytes.

use std::fmt::Write as _;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt;

use crate::Args;

/// The virtiofs tag of the shared folder.
pub(crate) const TAG: &str = "blokshare";

/// Host variables that describe the host, not the app: the guest sets its own.
const HOST_ONLY: &[&str] = &[
    "PATH", "HOME", "TMPDIR", "PWD", "OLDPWD", "SHELL", "SHLVL", "_",
];
const HOST_ONLY_PREFIXES: &[&str] = &["DYLD_", "LD_", "__CF", "XPC_", "SSH_"];

/// Writes the start-up script and this start's environment into the root filesystem, and returns
/// the guest's command: the script, then the environment file it reads and deletes.
pub(crate) fn write(
    args: &Args,
    env: impl Iterator<Item = (String, String)>,
) -> Result<Vec<String>, String> {
    write_resolv_conf(args)?;
    let text = render(args);
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    let name = format!("{:016x}.sh", hasher.finish());
    let dir = args.root.join(".blok-run");
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    // shortcut: scripts are kept, one per distinct start-up; `blokctl dev` starts few kinds.
    let path = dir.join(&name);
    if !path.exists() {
        // Helpers starting at once write the same bytes: the rename keeps one whole file.
        let tmp = dir.join(format!("{name}.{}", std::process::id()));
        std::fs::write(&tmp, &text).map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &path).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    // The environment may hold secrets: only its owner reads it, and only until the guest starts.
    let env_name = format!("env-{}", std::process::id());
    let env_path = dir.join(&env_name);
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&env_path)
        .and_then(|mut file| file.write_all(exports(env).as_bytes()))
        .map_err(|e| format!("{}: {e}", env_path.display()))?;
    Ok(vec![
        format!("/.blok-run/{name}"),
        format!("/.blok-run/{env_name}"),
    ])
}

/// The guest asks the host's own nameservers, over TCP: TSI carries TCP only.
fn write_resolv_conf(args: &Args) -> Result<(), String> {
    let host = std::fs::read_to_string("/etc/resolv.conf").unwrap_or_default();
    let path = args.root.join("etc/resolv.conf");
    let tmp = args
        .root
        .join(format!("etc/resolv.conf.{}", std::process::id()));
    std::fs::write(&tmp, resolv_conf(&host)).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("{}: {e}", path.display()))
}

fn resolv_conf(host: &str) -> String {
    let mut out = String::new();
    for line in host.lines() {
        if line.starts_with("nameserver") || line.starts_with("search") {
            let _ = writeln!(out, "{line}");
        }
    }
    out.push_str("options use-vc\n");
    out
}

fn render(args: &Args) -> String {
    let mut out = String::from("set -e\n. \"$1\"\nrm -f \"$1\"\n");
    let share = quote(&args.share);
    let _ = writeln!(out, "mkdir -p {share}\nmount -t virtiofs {TAG} {share}");
    for (src, dst) in &args.binds {
        let (src, dst) = (quote(src), quote(dst));
        let _ = writeln!(out, "mkdir -p {dst}\nmount --bind {src} {dst}");
    }
    let _ = writeln!(
        out,
        "cd {}",
        quote(args.cwd.as_deref().unwrap_or(&args.share))
    );
    let command: Vec<String> = args.command.iter().map(|arg| quote(arg)).collect();
    let _ = writeln!(out, "exec {}", command.join(" "));
    out
}

fn exports(env: impl Iterator<Item = (String, String)>) -> String {
    let mut env: Vec<(String, String)> = env.filter(|(key, _)| passes(key)).collect();
    env.sort();
    let mut out = String::new();
    for (key, value) in env {
        let _ = writeln!(out, "export {key}={}", quote(&value));
    }
    out
}

/// A variable the guest gets: a name the shell can export, that describes the app, not the host.
fn passes(key: &str) -> bool {
    let mut chars = key.chars();
    let identifier = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    identifier
        && !HOST_ONLY.contains(&key)
        && !HOST_ONLY_PREFIXES
            .iter()
            .any(|prefix| key.starts_with(prefix))
}

fn quote(raw: &str) -> String {
    format!("'{}'", raw.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::{exports, render, resolv_conf};
    use crate::Args;

    #[test]
    fn the_hosts_nameservers_over_tcp() {
        let host = "# managed\nsearch lan\nnameserver 100.100.100.100\noptions ndots:2\n";
        assert_eq!(
            resolv_conf(host),
            "search lan\nnameserver 100.100.100.100\noptions use-vc\n"
        );
    }

    #[test]
    fn exports_the_apps_variables_quoted_not_the_hosts() {
        let env = [
            ("BLOK_X", "it's"),
            ("PATH", "/opt/homebrew/bin"),
            ("DYLD_X", "1"),
            ("A-B", "1"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()));
        assert_eq!(exports(env.into_iter()), "export BLOK_X='it'\\''s'\n");
    }

    #[test]
    fn reads_the_environment_mounts_and_runs_the_command_quoted() {
        let args = Args {
            libkrun: "/l".into(),
            root: "/r".into(),
            share: "/Users/a b/app".to_owned(),
            cpus: 1,
            ram_mib: 512,
            binds: vec![(
                "/Users/a b/app/.blok/vm/nm".to_owned(),
                "/Users/a b/app/node_modules".to_owned(),
            )],
            cwd: None,
            command: vec![
                "node".to_owned(),
                "-e".to_owned(),
                "console.log('hi')".to_owned(),
            ],
        };
        assert_eq!(
            render(&args),
            "set -e\n. \"$1\"\nrm -f \"$1\"\n\
             mkdir -p '/Users/a b/app'\nmount -t virtiofs blokshare '/Users/a b/app'\n\
             mkdir -p '/Users/a b/app/node_modules'\n\
             mount --bind '/Users/a b/app/.blok/vm/nm' '/Users/a b/app/node_modules'\n\
             cd '/Users/a b/app'\n\
             exec 'node' '-e' 'console.log('\\''hi'\\'')'\n"
        );
    }
}
