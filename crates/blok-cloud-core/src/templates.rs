//! The frozen commands the control plane runs on a host over SSH (mirrored by `lib/hosts/ssh-templates.ts`
//! in well-prado/blok-cloud). Nothing else is ever sent to a host: every value that varies goes through
//! [`quote`], and every secret goes on stdin, never in the command line.
//!
//! A [`Rendered`] script is POSIX `sh`. Run it with [`Rendered::remote_command`] as the one remote
//! command of `ssh`, so the host's login shell (bash, zsh, fish) never parses it.

/// Where the agent keeps its ledger, keys and enrollment token.
pub const AGENT_DATA_DIR: &str = "/var/lib/blok-agent";
/// The one-time enrollment token (`bke_…`) [`Template::StartAgentWithToken`] leaves for the agent:
/// mode `0600`, read and deleted by `blokctl agent run` when it enrolls.
pub const ENROLL_TOKEN_FILE: &str = "/var/lib/blok-agent/enroll.token";
/// The systemd unit [`Template::WriteAgentUnit`] writes.
pub const AGENT_UNIT_PATH: &str = "/etc/systemd/system/blok-agent.service";
/// The unit's name.
pub const AGENT_UNIT: &str = "blok-agent.service";
/// Where [`Template::InstallBlokctl`] installs the binary.
pub const BLOKCTL_PATH: &str = "/usr/local/bin/blokctl";
/// What [`Template::InstallPackages`] installs. Without `netavark` in the list, Ubuntu's Podman takes
/// the old CNI plugins, four times slower with 40 sandboxes at once (CLOUD-385). `netavark` runs
/// `iptables` and does not bring it.
pub const PACKAGES: [&str; 9] = [
    "podman",
    "netavark",
    "iptables",
    "wireguard-tools",
    "nftables",
    "iproute2",
    "curl",
    "git",
    "zstd",
];
/// The user `blokctl edge` runs as: what parses the internet's requests is not root.
pub const EDGE_USER: &str = "blok-edge";
/// The edge's configuration, written by the agent in a folder [`EDGE_USER`] reads and cannot change.
pub const EDGE_FILE: &str = "/run/blok-edge/edge.json";
/// The edge's admin socket, in a folder of its own that systemd makes for it: only it and root open it.
pub const EDGE_SOCKET: &str = "/run/blok-edge-admin/edge.sock";
/// The systemd unit [`Template::StartEdge`] writes.
pub const EDGE_UNIT_PATH: &str = "/etc/systemd/system/blok-edge.service";
/// The same unit once more: it serves the ports while the first one restarts (`blok-refresh.sh`), and
/// never starts at boot.
pub const EDGE_NEXT_UNIT_PATH: &str = "/etc/systemd/system/blok-edge-next.service";
/// Where [`Template::RefreshInTurn`] installs `blok-refresh.sh`.
pub const REFRESH_PATH: &str = "/usr/local/lib/blok-refresh";
/// Keeps needrestart, which Ubuntu runs after every update, away from BLOK's services (CLOUD-588).
pub const NEEDRESTART_PATH: &str = "/etc/needrestart/conf.d/blok.conf";
/// Runs [`REFRESH_PATH`]. It ends within the host's five minutes, so two hosts never restart together.
pub const REFRESH_UNIT_TEXT: &str = "\
[Unit]
Description=BLOK edge and agent on the updated libraries

[Service]
Type=oneshot
ExecStart=/usr/local/lib/blok-refresh
TimeoutStartSec=290
";
pub const REFRESH_TIMER_TEXT: &str = "\
[Unit]
Description=BLOK edge and agent on the updated libraries, at this host's turn

[Timer]
OnCalendar=*:0/5
AccuracySec=1s

[Install]
WantedBy=timers.target
";
/// The edge's unit. After a boot it waits for the agent to write [`EDGE_FILE`].
/// It holds no capability but the one for ports 80 and 443. Keys and configuration are on tmpfs. The
/// socket's folder stays when it stops: the edge that takes its place has its socket there.
pub const EDGE_UNIT_TEXT: &str = "\
[Unit]
Description=BLOK edge
After=network-online.target
Wants=network-online.target
StartLimitIntervalSec=0

[Service]
ExecStart=/bin/sh -c \"until [ -s /run/blok-edge/edge.json ]; do sleep 1; done; exec /usr/local/bin/blokctl edge --config /run/blok-edge/edge.json\"
User=blok-edge
RuntimeDirectory=blok-edge-admin
RuntimeDirectoryMode=0700
RuntimeDirectoryPreserve=yes
AmbientCapabilities=CAP_NET_BIND_SERVICE
CapabilityBoundingSet=CAP_NET_BIND_SERVICE
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
PrivateDevices=yes
LimitNOFILE=1048576
Restart=always
RestartSec=1
TimeoutStopSec=45

[Install]
WantedBy=multi-user.target
";

/// The Linux distributions bootstrap supports (Debian 13, Ubuntu 24.04): all apt-based, with a Podman
/// that has Quadlet (4.4 or newer; Debian 12 has 4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Distro {
    Debian,
    Ubuntu,
}

impl Distro {
    /// From `/etc/os-release` (the output of [`Template::ReadOsRelease`]): its `ID`, or an `ID_LIKE`
    /// naming debian or ubuntu. Debian 12 is refused: its Podman has no Quadlet.
    pub fn from_os_release(text: &str) -> Option<Self> {
        let field = |key: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
                .map(|v| v.trim().trim_matches('"').trim_matches('\'').to_owned())
        };
        let id = field("ID").unwrap_or_default();
        let like = field("ID_LIKE").unwrap_or_default();
        match id.as_str() {
            "debian" if field("VERSION_ID").as_deref() == Some("12") => None,
            "debian" => Some(Self::Debian),
            "ubuntu" => Some(Self::Ubuntu),
            _ if like.split_whitespace().any(|w| w == "ubuntu") => Some(Self::Ubuntu),
            _ if like.split_whitespace().any(|w| w == "debian") => Some(Self::Debian),
            _ => None,
        }
    }
}

/// One command the control plane may run on a host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Template {
    /// `cat /etc/os-release`.
    ReadOsRelease,
    /// `uname -m` (the architecture: `x86_64`, `aarch64`).
    Uname,
    /// Installs [`PACKAGES`] with apt, non-interactive, and makes Docker Hub the registry of an image
    /// named without one (`FROM oven/bun:1`), which Podman refuses on both distributions. A registry
    /// the owner chose stays.
    InstallPackages { distro: Distro },
    /// Downloads `url` over HTTPS, refuses it unless its SHA-256 is `sha256`, installs it at
    /// [`BLOKCTL_PATH`] and checks that `blokctl --version` names `version`.
    InstallBlokctl {
        version: String,
        sha256: String,
        url: String,
    },
    /// Installs the pinned gVisor, checked against its SHA-512: apps that sleep run under it (ADR
    /// 0058). A host where this fails works, and its apps stay awake.
    InstallGvisor,
    /// Lets the system's updates install by themselves, and has `blok-refresh.sh` restart the edge and the
    /// agent after one, in order and one host at a time (CLOUD-588).
    RefreshInTurn,
    /// Makes [`EDGE_USER`], writes [`EDGE_UNIT_PATH`] and [`EDGE_NEXT_UNIT_PATH`], and starts the edge, in the place of the Caddy
    /// that hosts of BLOK before 3.0.0-beta.15 have on the same ports.
    StartEdge,
    /// Writes [`AGENT_UNIT_PATH`] (on stdin) running `blokctl agent run --control <url> --data
    /// /var/lib/blok-agent`, then reloads systemd.
    WriteAgentUnit { control_url: String },
    /// Writes the enrollment token (stdin, never argv) to [`ENROLL_TOKEN_FILE`] and starts the agent.
    StartAgentWithToken { token: String },
    /// `systemctl is-active blok-agent.service`.
    AgentStatus,
    /// Stops and disables the agent (a removed host).
    StopAgent,
}

/// A rendered template: the script, and what to write to its stdin.
#[derive(Clone, PartialEq, Eq)]
pub struct Rendered {
    /// A POSIX `sh` script. Contains no secret.
    pub argv_script: String,
    /// What the script reads on stdin; may hold a secret (the enrollment token).
    pub stdin: Option<String>,
}

impl std::fmt::Debug for Rendered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rendered")
            .field("argv_script", &self.argv_script)
            .field("stdin", &self.stdin.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

impl Rendered {
    /// The one remote command for `ssh host -- <this>`: `sh -c '<script>'`, so the script runs under
    /// `sh` whatever the user's login shell is.
    pub fn remote_command(&self) -> String {
        format!("sh -c {}", quote(&self.argv_script))
    }
}

/// Quotes `value` as one POSIX shell word: unchanged when it only holds characters no shell treats
/// specially, else inside single quotes with each `'` written `'\''`. NUL cannot be in an argument
/// (C strings end there), so it is dropped.
pub fn quote(value: &str) -> String {
    let value: String = value.chars().filter(|c| *c != '\0').collect();
    let safe = |c: char| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c);
    if !value.is_empty() && value.chars().all(safe) {
        return value;
    }
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for c in value.chars() {
        if c == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

/// Quotes one argument of a systemd `ExecStart=` line: double quotes with `\` and `"` escaped, and
/// `%` and `$` doubled so systemd expands neither specifiers nor variables.
pub fn systemd_quote(value: &str) -> String {
    let mut out = String::from("\"");
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '%' => out.push_str("%%"),
            '$' => out.push_str("$$"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\0' => {}
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Renders a template into its script and stdin.
pub fn render(template: &Template) -> Rendered {
    let plain = |script: String| Rendered {
        argv_script: script,
        stdin: None,
    };
    match template {
        Template::ReadOsRelease => plain("cat /etc/os-release".to_owned()),
        Template::Uname => plain("uname -m".to_owned()),
        Template::InstallPackages { distro } => plain(install_packages(*distro)),
        Template::InstallBlokctl {
            version,
            sha256,
            url,
        } => plain(install_blokctl(version, sha256, url)),
        Template::InstallGvisor => plain(include_str!("../install-gvisor.sh").to_owned()),
        Template::RefreshInTurn => plain(refresh_in_turn()),
        Template::StartEdge => Rendered {
            argv_script: start_edge(),
            stdin: Some(EDGE_UNIT_TEXT.to_owned()),
        },
        Template::WriteAgentUnit { control_url } => Rendered {
            argv_script: format!(
                "set -eu\numask 022\ncat > {AGENT_UNIT_PATH}.tmp\nmv {AGENT_UNIT_PATH}.tmp {AGENT_UNIT_PATH}\nsystemctl daemon-reload\n"
            ),
            stdin: Some(agent_unit(control_url)),
        },
        Template::StartAgentWithToken { token } => Rendered {
            argv_script: start_agent(),
            stdin: Some(format!("{token}\n")),
        },
        Template::AgentStatus => plain(format!("systemctl is-active {AGENT_UNIT}")),
        Template::StopAgent => plain(format!(
            "set -eu\nsystemctl disable --now {AGENT_UNIT} || true\nrm -f {ENROLL_TOKEN_FILE}\n"
        )),
    }
}

fn install_packages(distro: Distro) -> String {
    // Both distributions ship every package in their own archive (Ubuntu's `universe` for Podman).
    let universe = match distro {
        Distro::Debian => "",
        Distro::Ubuntu => "add-apt-repository -y universe >/dev/null 2>&1 || true\n",
    };
    format!(
        "set -eu\nexport DEBIAN_FRONTEND=noninteractive\n{universe}apt-get update -q\n\
         apt-get install -y -q --no-install-recommends {}\n\
         if ! grep -rqs '^[[:space:]]*unqualified-search-registries' /etc/containers/registries.conf /etc/containers/registries.conf.d; then\n\
         install -d -m 0755 /etc/containers/registries.conf.d\n\
         printf '%s\\n' 'unqualified-search-registries = [\"docker.io\"]' > /etc/containers/registries.conf.d/000-blok.conf\n\
         fi\n",
        PACKAGES.join(" ")
    )
}

fn refresh_in_turn() -> String {
    let units = "/etc/systemd/system/blok-refresh";
    format!(
        "set -eu\numask 022\ninstall -d -m 0755 /etc/needrestart/conf.d\n\
         printf '%s' {} > {NEEDRESTART_PATH}\n\
         printf '%s' {} > {REFRESH_PATH}.tmp\nchmod 0755 {REFRESH_PATH}.tmp\nmv {REFRESH_PATH}.tmp {REFRESH_PATH}\n\
         printf '%s' {} > {units}.service\nprintf '%s' {} > {units}.timer\n\
         systemctl daemon-reload\nsystemctl enable --now blok-refresh.timer\n",
        quote(include_str!("../needrestart.conf")),
        quote(include_str!("../blok-refresh.sh")),
        quote(REFRESH_UNIT_TEXT),
        quote(REFRESH_TIMER_TEXT),
    )
}

fn start_edge() -> String {
    format!(
        "set -eu\numask 022\n\
         id {EDGE_USER} >/dev/null 2>&1 || useradd --system --user-group --no-create-home --home-dir /nonexistent --shell /usr/sbin/nologin {EDGE_USER}\n\
         cat > {EDGE_UNIT_PATH}.tmp\nmv {EDGE_UNIT_PATH}.tmp {EDGE_UNIT_PATH}\n\
         cp {EDGE_UNIT_PATH} {EDGE_NEXT_UNIT_PATH}\nsystemctl daemon-reload\n\
         if [ -e /etc/caddy/Caddyfile ]; then systemctl disable --now caddy.service || true; fi\n\
         systemctl enable --now blok-edge.service\n"
    )
}

fn install_blokctl(version: &str, sha256: &str, url: &str) -> String {
    format!(
        "set -eu\n\
         tmp=$(mktemp -d)\n\
         trap 'rm -rf \"$tmp\"' EXIT\n\
         curl -fsSL --proto =https --tlsv1.2 -o \"$tmp/blokctl\" {url}\n\
         printf '%s  %s\\n' {sha} \"$tmp/blokctl\" | sha256sum -c -\n\
         install -m 0755 \"$tmp/blokctl\" {BLOKCTL_PATH}\n\
         {BLOKCTL_PATH} --version | grep -F -- {version} >/dev/null\n",
        url = quote(url),
        sha = quote(sha256),
        version = quote(version),
    )
}

/// The agent's systemd unit.
pub fn agent_unit(control_url: &str) -> String {
    format!(
        "[Unit]\nDescription=BLOK Cloud agent\nAfter=network-online.target\nWants=network-online.target\n\n\
         [Service]\nExecStart={BLOKCTL_PATH} agent run --control {} --data {AGENT_DATA_DIR} \
         --edge file --edge-file {EDGE_FILE} --edge-socket {EDGE_SOCKET} --edge-user {EDGE_USER}\n\
         Restart=always\nRestartSec=5\nKillSignal=SIGTERM\nTimeoutStopSec=60\n\n\
         [Install]\nWantedBy=multi-user.target\n",
        systemd_quote(control_url)
    )
}

fn start_agent() -> String {
    format!(
        "set -eu\numask 077\ninstall -d -m 0700 {AGENT_DATA_DIR}\n\
         head -n 1 > {ENROLL_TOKEN_FILE}.tmp\nmv {ENROLL_TOKEN_FILE}.tmp {ENROLL_TOKEN_FILE}\n\
         systemctl enable {AGENT_UNIT}\nsystemctl restart {AGENT_UNIT}\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOSTILE: [&str; 14] = [
        "",
        "plain",
        "a b",
        "it's",
        "'",
        "''",
        "$(reboot)",
        "`reboot`",
        "${HOME}",
        "a\nb; rm -rf /",
        "\"; rm -rf / #",
        "*?[]~!&|<>(){}#",
        "\\'\\",
        "é ünïcode ✓",
    ];

    #[test]
    fn quotes_safe_words_unchanged_and_the_rest_in_single_quotes() {
        assert_eq!(quote("plain"), "plain");
        assert_eq!(
            quote("https://x.example/a-b_c.d?"),
            "'https://x.example/a-b_c.d?'"
        );
        assert_eq!(quote(""), "''");
        assert_eq!(quote("it's"), "'it'\\''s'");
        assert_eq!(quote("$(reboot)"), "'$(reboot)'");
        assert_eq!(quote("`id`"), "'`id`'");
        assert_eq!(quote("a\nb"), "'a\nb'");
        assert_eq!(quote("a\0b"), "ab");
        for value in HOSTILE {
            let q = quote(value);
            if q.starts_with('\'') {
                // Inside single quotes nothing is special but `'`, which only appears escaped.
                let inner = &q[1..q.len() - 1];
                assert!(
                    !inner.replace("'\\''", "").contains('\''),
                    "{value:?} -> {q}"
                );
            }
        }
    }

    /// The real property: `sh` reads every quoted value back as exactly that value.
    #[cfg(unix)]
    #[test]
    fn sh_reads_every_quoted_value_back() -> Result<(), std::io::Error> {
        for value in HOSTILE {
            let out = std::process::Command::new("sh")
                .arg("-c")
                .arg(format!("printf '%s' {}", quote(value)))
                .output()?;
            assert_eq!(String::from_utf8_lossy(&out.stdout), value, "{value:?}");
            // Twice: quoted inside the script that `remote_command` quotes again.
            let rendered = Rendered {
                argv_script: format!("printf '%s' {}", quote(value)),
                stdin: None,
            };
            let out = std::process::Command::new("sh")
                .arg("-c")
                .arg(rendered.remote_command())
                .output()?;
            assert_eq!(String::from_utf8_lossy(&out.stdout), value, "{value:?}");
        }
        Ok(())
    }

    #[test]
    fn hostile_install_values_stay_inside_their_quotes() {
        let r = render(&Template::InstallBlokctl {
            version: "3.0.0'; reboot; '".into(),
            sha256: "$(reboot)".into(),
            url: "https://x/`reboot`\nreboot".into(),
        });
        assert!(
            r.argv_script
                .contains("grep -F -- '3.0.0'\\''; reboot; '\\'''")
        );
        assert!(r.argv_script.contains("printf '%s  %s\\n' '$(reboot)'"));
        assert!(
            r.argv_script
                .contains("-o \"$tmp/blokctl\" 'https://x/`reboot`\nreboot'")
        );
        assert!(r.argv_script.contains("sha256sum -c -"));
        assert_eq!(r.stdin, None);
    }

    #[test]
    fn the_enrollment_token_goes_on_stdin_never_in_the_script() {
        let r = render(&Template::StartAgentWithToken {
            token: "bke_secret".into(),
        });
        assert!(!r.argv_script.contains("bke_secret"));
        assert!(!r.remote_command().contains("bke_secret"));
        assert_eq!(r.stdin.as_deref(), Some("bke_secret\n"));
        assert!(r.argv_script.contains("umask 077"));
        assert!(!format!("{r:?}").contains("bke_secret"));
    }

    #[test]
    fn the_agent_unit_quotes_the_control_url_for_systemd() {
        let r = render(&Template::WriteAgentUnit {
            control_url: "https://cp.example/%h$X\"".into(),
        });
        let unit = r.stdin.unwrap_or_default();
        assert!(unit.contains(
            "ExecStart=/usr/local/bin/blokctl agent run --control \"https://cp.example/%%h$$X\\\"\" --data /var/lib/blok-agent --edge file --edge-file /run/blok-edge/edge.json --edge-socket /run/blok-edge-admin/edge.sock --edge-user blok-edge\n"
        ));
        assert!(r.argv_script.contains("systemctl daemon-reload"));
    }

    /// The unit names its paths itself, so the text and the constants the agent gets must agree.
    #[test]
    fn the_edge_unit_runs_what_the_agent_drives_without_root() {
        let r = render(&Template::StartEdge);
        let unit = r.stdin.unwrap_or_default();
        assert!(unit.contains(&format!(
            "ExecStart=/bin/sh -c \"until [ -s {EDGE_FILE} ]; do sleep 1; done; exec {BLOKCTL_PATH} edge --config {EDGE_FILE}\"\n"
        )));
        assert!(unit.contains(&format!("\nUser={EDGE_USER}\n")));
        let folder = EDGE_SOCKET.trim_start_matches("/run/");
        let folder = folder.trim_end_matches("/edge.sock");
        assert!(unit.contains(&format!("\nRuntimeDirectory={folder}\n")));
        assert!(!EDGE_FILE.starts_with(&format!("/run/{folder}/")));
        assert!(r.argv_script.contains("disable --now caddy.service"));
    }

    #[test]
    fn an_update_restarts_the_edge_and_the_agent_in_turn() {
        let script = render(&Template::RefreshInTurn).argv_script;
        assert!(script.contains("$nrconf{override_rc}{qr(^blok-)} = 0;"));
        assert!(script.contains(&format!("mv {REFRESH_PATH}.tmp {REFRESH_PATH}\n")));
        assert!(script.contains("systemctl enable --now blok-refresh.timer"));
        assert!(REFRESH_UNIT_TEXT.contains(&format!("ExecStart={REFRESH_PATH}\n")));
        let edge = render(&Template::StartEdge).argv_script;
        assert!(edge.contains(&format!("cp {EDGE_UNIT_PATH} {EDGE_NEXT_UNIT_PATH}\n")));
        assert!(EDGE_UNIT_TEXT.contains("RuntimeDirectoryPreserve=yes\n"));
    }

    #[test]
    fn installs_the_packages_on_both_distributions() {
        for distro in [Distro::Debian, Distro::Ubuntu] {
            let r = render(&Template::InstallPackages { distro });
            assert!(r.argv_script.contains(
                "apt-get install -y -q --no-install-recommends podman netavark iptables wireguard-tools nftables iproute2 curl git"
            ));
            assert!(r.argv_script.contains(
                "printf '%s\\n' 'unqualified-search-registries = [\"docker.io\"]' > /etc/containers/registries.conf.d/000-blok.conf\n"
            ));
        }
    }

    #[test]
    fn reads_the_distribution() {
        assert_eq!(
            Distro::from_os_release("PRETTY_NAME=\"Debian\"\nID=debian\nVERSION_ID=\"13\"\n"),
            Some(Distro::Debian)
        );
        assert_eq!(
            Distro::from_os_release("ID=debian\nVERSION_ID=\"12\"\n"),
            None
        );
        assert_eq!(
            Distro::from_os_release("ID=ubuntu\nID_LIKE=debian\n"),
            Some(Distro::Ubuntu)
        );
        assert_eq!(
            Distro::from_os_release("ID=pop\nID_LIKE=\"ubuntu debian\"\n"),
            Some(Distro::Ubuntu)
        );
        assert_eq!(Distro::from_os_release("ID=fedora\n"), None);
    }
}
