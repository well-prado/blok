//! Modular, pluggable runtime specifications and host-machine readiness model (Ring 1 — pure, zero I/O).
//!
//! Runtimes are strictly opt-in plugins: a project activates only the languages it uses in
//! `blok.json`, and Blok verifies host availability with actionable per-OS install instructions
//! before attempting execution.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Canonical built-in runtime identifiers (open string namespace so third-party plugins fit seamlessly).
pub const RUNTIME_NATIVE: &str = "native";
pub const RUNTIME_WASI: &str = "runtime.wasi";
pub const RUNTIME_NODEJS: &str = "runtime.nodejs";
pub const RUNTIME_BUN: &str = "runtime.bun";
pub const RUNTIME_DENO: &str = "runtime.deno";
pub const RUNTIME_PYTHON3: &str = "runtime.python3";
pub const RUNTIME_GO: &str = "runtime.go";
pub const RUNTIME_RUST: &str = "runtime.rust";
pub const RUNTIME_JAVA: &str = "runtime.java";
pub const RUNTIME_KOTLIN: &str = "runtime.kotlin";
pub const RUNTIME_CSHARP: &str = "runtime.csharp";
pub const RUNTIME_PHP: &str = "runtime.php";
pub const RUNTIME_RUBY: &str = "runtime.ruby";
pub const RUNTIME_ELIXIR: &str = "runtime.elixir";
pub const RUNTIME_SWIFT: &str = "runtime.swift";
pub const RUNTIME_DART: &str = "runtime.dart";

/// Target operating system for actionable installation hints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HostOs {
    MacOs,
    Linux,
    Windows,
}

impl HostOs {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MacOs => "macos",
            Self::Linux => "linux",
            Self::Windows => "windows",
        }
    }
}

/// Actionable per-OS installation guidance shown by `blokctl` when a required runtime is absent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallHints {
    pub macos: String,
    pub linux: String,
    pub windows: String,
    pub url: String,
}

impl InstallHints {
    pub fn for_os(&self, os: HostOs) -> &str {
        match os {
            HostOs::MacOs => &self.macos,
            HostOs::Linux => &self.linux,
            HostOs::Windows => &self.windows,
        }
    }
}

/// Host binary requirement checked before starting a language runtime.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostBinaryRequirement {
    pub binary: String,
    pub version_args: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_version: Option<String>,
    pub install_hints: InstallHints,
}

/// Execution transport used by a runtime plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum RuntimeTransport {
    InProcess,
    WasiComponent,
    GrpcSidecar {
        default_port: u16,
        command: Vec<String>,
    },
}

/// Declarative specification of a pluggable Blok runtime (built-in or third-party).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimePluginSpec {
    pub id: String,
    pub display_name: String,
    pub description: String,
    pub transport: RuntimeTransport,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub host_requirements: Vec<HostBinaryRequirement>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub default_enabled: bool,
}

/// Per-runtime project configuration entry inside `blok.json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnabledRuntimeConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub options: BTreeMap<String, Value>,
}

/// Project-level runtime selection declared in `blok.json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectRuntimeConfig {
    #[serde(default)]
    pub enabled: BTreeMap<String, EnabledRuntimeConfig>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub custom_plugins: Vec<RuntimePluginSpec>,
}

impl ProjectRuntimeConfig {
    pub fn with_runtime(mut self, id: impl Into<String>, cfg: EnabledRuntimeConfig) -> Self {
        self.enabled.insert(id.into(), cfg);
        self
    }

    pub fn with_default_runtime(self, id: impl Into<String>) -> Self {
        self.with_runtime(id, EnabledRuntimeConfig::default())
    }
}

/// Outcome of probing a single host binary on the user's computer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum BinaryCheckOutcome {
    Installed { version: Option<String> },
    Missing,
    VersionTooOld { found: String, required: String },
}

impl BinaryCheckOutcome {
    pub const fn is_ready(&self) -> bool {
        matches!(self, Self::Installed { .. })
    }
}

/// Readiness report for a single host binary requirement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequirementReport {
    pub binary: String,
    pub outcome: BinaryCheckOutcome,
    pub install_instruction: String,
    pub docs_url: String,
}

/// Readiness report for one runtime enabled by the project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeProbeReport {
    pub runtime_id: String,
    pub display_name: String,
    pub ready: bool,
    pub requirements: Vec<RequirementReport>,
}

/// Aggregated machine-readiness report produced before running a project or via `blokctl doctor`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectReadinessReport {
    pub host_os: HostOs,
    pub ready: bool,
    pub runtimes: Vec<RuntimeProbeReport>,
    pub unknown_runtimes: Vec<String>,
    pub diagnostics: Vec<String>,
}

impl ProjectReadinessReport {
    /// Builds a clear, actionable message telling the developer which runtimes must be installed first.
    pub fn format_actionable_error(&self) -> String {
        let mut lines = Vec::new();
        for rt in &self.runtimes {
            if rt.ready {
                continue;
            }
            for req in &rt.requirements {
                match &req.outcome {
                    BinaryCheckOutcome::Missing => {
                        lines.push(format!(
                            "- {} ({}) requires `{}` on this machine. Install it first: `{}` ({})",
                            rt.display_name,
                            rt.runtime_id,
                            req.binary,
                            req.install_instruction,
                            req.docs_url
                        ));
                    }
                    BinaryCheckOutcome::VersionTooOld { found, required } => {
                        lines.push(format!(
                            "- {} ({}) requires `{}` >= {required}, found {found}. Upgrade with: `{}` ({})",
                            rt.display_name,
                            rt.runtime_id,
                            req.binary,
                            req.install_instruction,
                            req.docs_url
                        ));
                    }
                    BinaryCheckOutcome::Installed { .. } => {}
                }
            }
        }
        for unknown in &self.unknown_runtimes {
            lines.push(format!(
                "- Runtime \"{unknown}\" is not installed as a plugin. Register it or run `blokctl runtime add {unknown}`."
            ));
        }
        if lines.is_empty() {
            "All required runtimes are ready.".to_owned()
        } else {
            format!(
                "Missing or incompatible host runtimes required by this Blok project:\n{}",
                lines.join("\n")
            )
        }
    }
}

/// Normalizes runtime identifiers and ADR 0016 legacy JavaScript aliases (`nodejs`, `typescript`, `ts`)
/// into canonical `runtime.*` IDs; never silently selects Bun or Deno for legacy JS aliases.
pub fn normalize_runtime_id(raw: &str) -> (String, Option<String>) {
    let trimmed = raw.trim();
    match trimmed {
        "nodejs" | "typescript" | "ts" => (
            RUNTIME_NODEJS.to_owned(),
            Some(format!(
                "Legacy runtime alias \"{trimmed}\" normalized to \"{RUNTIME_NODEJS}\" (ADR 0016); update blok.json to \"{RUNTIME_NODEJS}\"."
            )),
        ),
        "wasi" | "wasm" => (RUNTIME_WASI.to_owned(), None),
        "bun" => (RUNTIME_BUN.to_owned(), None),
        "deno" => (RUNTIME_DENO.to_owned(), None),
        "python3" | "python" | "py" => (RUNTIME_PYTHON3.to_owned(), None),
        "go" | "golang" => (RUNTIME_GO.to_owned(), None),
        "rust" | "rs" => (RUNTIME_RUST.to_owned(), None),
        "java" => (RUNTIME_JAVA.to_owned(), None),
        "kotlin" | "kt" => (RUNTIME_KOTLIN.to_owned(), None),
        "csharp" | "cs" | "dotnet" => (RUNTIME_CSHARP.to_owned(), None),
        "php" => (RUNTIME_PHP.to_owned(), None),
        "ruby" | "rb" => (RUNTIME_RUBY.to_owned(), None),
        "elixir" | "ex" => (RUNTIME_ELIXIR.to_owned(), None),
        "swift" => (RUNTIME_SWIFT.to_owned(), None),
        "dart" => (RUNTIME_DART.to_owned(), None),
        other => (other.to_owned(), None),
    }
}

/// Extracts the first `major.minor[.patch]` semantic version triple from arbitrary CLI version output.
pub fn extract_semver_triple(raw: &str) -> Option<(u64, u64, u64)> {
    // Java first says which `JAVA_TOOL_OPTIONS` it took, and a proxy's address there is no version.
    let said = raw.lines().filter(|line| !line.starts_with("Picked up "));
    let tokens = said.flat_map(|l| l.split(|c: char| !c.is_ascii_alphanumeric() && c != '.'));
    for token in tokens {
        let cleaned = token
            .trim_start_matches(|c: char| c.is_ascii_alphabetic())
            .trim_matches('.');
        let mut parts = cleaned.split('.');
        let Some(maj) = parts.next().and_then(|p| p.parse::<u64>().ok()) else {
            continue;
        };
        let Some(min) = parts.next().and_then(|p| p.parse::<u64>().ok()) else {
            continue;
        };
        let patch = parts
            .next()
            .and_then(|p| p.parse::<u64>().ok())
            .unwrap_or(0);
        return Some((maj, min, patch));
    }
    None
}

/// Returns `true` when `found` is greater than or equal to `required` using semver comparison.
pub fn version_meets_min(found: &str, required: &str) -> bool {
    let Some(f) = extract_semver_triple(found) else {
        return false;
    };
    let Some(r) = extract_semver_triple(required) else {
        return true;
    };
    f >= r
}

struct SidecarCatalogRow {
    id: &'static str,
    display_name: &'static str,
    default_port: u16,
    binary: &'static str,
    version_args: &'static [&'static str],
    min_version: &'static str,
    aliases: &'static [&'static str],
    macos: &'static str,
    linux: &'static str,
    windows: &'static str,
    url: &'static str,
}

const BUILTIN_SIDECARS: &[SidecarCatalogRow] = &[
    SidecarCatalogRow {
        id: RUNTIME_NODEJS,
        display_name: "Node.js",
        default_port: 9010,
        binary: "node",
        version_args: &["--version"],
        min_version: "20.0.0",
        aliases: &["nodejs", "typescript", "ts"],
        macos: "brew install node@26",
        linux: "curl -fsSL https://deb.nodesource.com/setup_26.x | sudo -E bash - && sudo apt-get install -y nodejs",
        windows: "winget install OpenJS.NodeJS.LTS",
        url: "https://nodejs.org",
    },
    SidecarCatalogRow {
        id: RUNTIME_BUN,
        display_name: "Bun",
        default_port: 9012,
        binary: "bun",
        version_args: &["--version"],
        min_version: "1.1.0",
        aliases: &[],
        macos: "curl -fsSL https://bun.sh/install | bash",
        linux: "curl -fsSL https://bun.sh/install | bash",
        windows: "powershell -c \"irm bun.sh/install.ps1 | iex\"",
        url: "https://bun.sh",
    },
    SidecarCatalogRow {
        id: RUNTIME_DENO,
        display_name: "Deno",
        default_port: 9013,
        binary: "deno",
        version_args: &["--version"],
        min_version: "2.0.0",
        aliases: &[],
        macos: "curl -fsSL https://deno.land/install.sh | sh",
        linux: "curl -fsSL https://deno.land/install.sh | sh",
        windows: "irm https://deno.land/install.ps1 | iex",
        url: "https://deno.com",
    },
    SidecarCatalogRow {
        id: RUNTIME_PYTHON3,
        display_name: "Python 3",
        default_port: 9007,
        binary: "python3",
        version_args: &["--version"],
        min_version: "3.10.0",
        aliases: &[],
        macos: "brew install python@3.12",
        linux: "sudo apt-get install -y python3 python3-venv",
        windows: "winget install Python.Python.3.12",
        url: "https://www.python.org/downloads/",
    },
    SidecarCatalogRow {
        id: RUNTIME_GO,
        display_name: "Go",
        default_port: 9001,
        binary: "go",
        version_args: &["version"],
        min_version: "1.22.0",
        aliases: &[],
        macos: "brew install go",
        linux: "sudo apt-get install -y golang-go",
        windows: "winget install GoLang.Go",
        url: "https://go.dev/dl/",
    },
    SidecarCatalogRow {
        id: RUNTIME_RUST,
        display_name: "Rust",
        default_port: 9002,
        binary: "rustc",
        version_args: &["--version"],
        min_version: "1.85.0",
        aliases: &[],
        macos: "curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh",
        linux: "curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh",
        windows: "winget install Rustlang.Rustup",
        url: "https://rustup.rs",
    },
    SidecarCatalogRow {
        id: RUNTIME_JAVA,
        display_name: "Java",
        default_port: 9003,
        binary: "java",
        version_args: &["-version"],
        min_version: "21.0.0",
        aliases: &[],
        macos: "brew install openjdk@21",
        linux: "sudo apt-get install -y openjdk-21-jdk",
        windows: "winget install EclipseAdoptium.Temurin.21.JDK",
        url: "https://adoptium.net",
    },
    SidecarCatalogRow {
        id: RUNTIME_KOTLIN,
        display_name: "Kotlin",
        default_port: 9011,
        binary: "kotlinc",
        version_args: &["-version"],
        min_version: "2.0.0",
        aliases: &[],
        macos: "brew install kotlin",
        linux: "sdk install kotlin",
        windows: "winget install JetBrains.Kotlin.Compiler",
        url: "https://kotlinlang.org",
    },
    SidecarCatalogRow {
        id: RUNTIME_CSHARP,
        display_name: "C# (.NET)",
        default_port: 9004,
        binary: "dotnet",
        version_args: &["--version"],
        min_version: "8.0.0",
        aliases: &[],
        macos: "brew install dotnet",
        linux: "sudo apt-get install -y dotnet-sdk-8.0",
        windows: "winget install Microsoft.DotNet.SDK.8",
        url: "https://dotnet.microsoft.com/download",
    },
    SidecarCatalogRow {
        id: RUNTIME_PHP,
        display_name: "PHP",
        default_port: 9005,
        binary: "php",
        version_args: &["--version"],
        min_version: "8.2.0",
        aliases: &[],
        macos: "brew install php",
        linux: "sudo apt-get install -y php-cli",
        windows: "winget install PHP.PHP",
        url: "https://www.php.net/downloads.php",
    },
    SidecarCatalogRow {
        id: RUNTIME_RUBY,
        display_name: "Ruby",
        default_port: 9006,
        binary: "ruby",
        version_args: &["--version"],
        min_version: "3.2.0",
        aliases: &[],
        macos: "brew install ruby",
        linux: "sudo apt-get install -y ruby-full",
        windows: "winget install RubyInstallerTeam.Ruby.3.3",
        url: "https://www.ruby-lang.org/en/downloads/",
    },
    SidecarCatalogRow {
        id: RUNTIME_ELIXIR,
        display_name: "Elixir",
        default_port: 10010,
        binary: "elixir",
        // `--version` starts with the version of Erlang.
        version_args: &["--short-version"],
        min_version: "1.18.0",
        aliases: &[],
        macos: "brew install elixir",
        linux: "sudo apt-get install -y elixir",
        windows: "winget install ElixirLang.Elixir",
        url: "https://elixir-lang.org/install.html",
    },
    SidecarCatalogRow {
        id: RUNTIME_SWIFT,
        display_name: "Swift",
        default_port: 9008,
        binary: "swift",
        version_args: &["--version"],
        min_version: "5.10.0",
        aliases: &[],
        macos: "xcode-select --install",
        linux: "https://www.swift.org/install/linux/",
        windows: "winget install Swift.Toolchain",
        url: "https://www.swift.org/install/",
    },
    SidecarCatalogRow {
        id: RUNTIME_DART,
        display_name: "Dart",
        default_port: 9009,
        binary: "dart",
        version_args: &["--version"],
        min_version: "3.4.0",
        aliases: &[],
        macos: "brew install dart-sdk",
        linux: "sudo apt-get install -y dart",
        windows: "choco install dart-sdk",
        url: "https://dart.dev/get-dart",
    },
];

/// Single source of truth for all built-in pluggable Blok runtimes (ports match `AGENTS.md`).
pub fn builtin_runtime_catalog() -> Vec<RuntimePluginSpec> {
    let mut specs = vec![
        RuntimePluginSpec {
            id: RUNTIME_NATIVE.to_owned(),
            display_name: "Native Rust".to_owned(),
            description: "In-process Rust nodes compiled directly into the host binary.".to_owned(),
            transport: RuntimeTransport::InProcess,
            host_requirements: vec![],
            aliases: vec![],
            default_enabled: true,
        },
        RuntimePluginSpec {
            id: RUNTIME_WASI.to_owned(),
            display_name: "WASI 0.2 Sandbox".to_owned(),
            description:
                "Embedded Wasmtime WASI 0.2 Component Model sandbox (zero host toolchain required)."
                    .to_owned(),
            transport: RuntimeTransport::WasiComponent,
            host_requirements: vec![],
            aliases: vec![],
            default_enabled: true,
        },
    ];
    specs.extend(BUILTIN_SIDECARS.iter().map(row_to_spec));
    specs
}

fn row_to_spec(row: &SidecarCatalogRow) -> RuntimePluginSpec {
    RuntimePluginSpec {
        id: row.id.to_owned(),
        display_name: row.display_name.to_owned(),
        description: format!(
            "Pluggable {} runtime sidecar over gRPC (port {}).",
            row.display_name, row.default_port
        ),
        transport: RuntimeTransport::GrpcSidecar {
            default_port: row.default_port,
            command: vec![row.binary.to_owned()],
        },
        host_requirements: vec![HostBinaryRequirement {
            binary: row.binary.to_owned(),
            version_args: row.version_args.iter().map(|s| (*s).to_owned()).collect(),
            min_version: Some(row.min_version.to_owned()),
            install_hints: InstallHints {
                macos: row.macos.to_owned(),
                linux: row.linux.to_owned(),
                windows: row.windows.to_owned(),
                url: row.url.to_owned(),
            },
        }],
        aliases: row.aliases.iter().map(|s| (*s).to_owned()).collect(),
        default_enabled: false,
    }
}

#[cfg(test)]
mod tests {
    use super::extract_semver_triple;

    #[test]
    fn javas_note_on_its_options_is_not_its_version() {
        let said = "Picked up JAVA_TOOL_OPTIONS: -Dhttps.proxyHost=127.0.0.1 -Dhttps.proxyPort=8080\n\
                    openjdk version \"21.0.13\" 2026-10-20\n";
        assert_eq!(extract_semver_triple(said), Some((21, 0, 13)));
        assert_eq!(extract_semver_triple("Python 3.12.4"), Some((3, 12, 4)));
    }
}
