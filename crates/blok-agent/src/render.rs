//! Shell quoting for the commands the agent runs and logs, and the certificate files the edge
//! serves. The files the host's tools read (Quadlet units, `wg-quick` config, nftables ruleset,
//! Caddy JSON) come from `blok_cloud_core::render`, shared with the control plane.

use std::path::PathBuf;

use blok_cloud_core::render::RenderError;

use crate::AgentError;

/// Quotes one argument for `sh` (single quotes; a `'` inside becomes `'\''`).
pub fn shell_quote(arg: &str) -> String {
    if !arg.is_empty()
        && arg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./:=@,+%".contains(&b))
    {
        return arg.to_owned();
    }
    format!("'{}'", arg.replace('\'', "'\\''"))
}

/// A command line with every argument quoted (for logs and unit `Exec` lines).
pub fn shell_line(args: &[&str]) -> String {
    args.iter()
        .map(|a| shell_quote(a))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The systemd unit name of an instance.
pub fn unit_name(instance: &str) -> String {
    format!("blok-{instance}.service")
}

/// A value of the config that does not fit the file it goes in.
#[allow(clippy::needless_pass_by_value)] // used as `map_err(render_err)`
pub(crate) fn render_err(e: RenderError) -> AgentError {
    AgentError::Invalid(e.to_string())
}

/// A certificate the edge serves: the control plane's chain and key, written `0600` on tmpfs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EdgeCert {
    pub id: String,
    pub hostnames: Vec<String>,
    pub chain_file: PathBuf,
    pub key_file: PathBuf,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_shell_arguments() {
        assert_eq!(shell_quote("apps/shop:rel_1"), "apps/shop:rel_1");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's; rm -rf /"), "'it'\\''s; rm -rf /'");
        assert_eq!(shell_quote(""), "''");
        assert_eq!(shell_line(&["podman", "pull", "x y"]), "podman pull 'x y'");
    }
}
