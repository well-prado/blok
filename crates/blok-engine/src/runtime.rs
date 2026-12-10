//! Pluggable Runtime Plugin architecture & host-machine readiness verification (Ring 2 — OCP + DIP).
//!
//! Zero `std::process` or OS calls live here: probing is inverted behind `HostBinaryProbe` so
//! `blok-triggers` supplies the real OS probe while tests verify every missing/outdated runtime
//! scenario deterministically in memory.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{
    BinaryCheckOutcome, BlokError, EnabledRuntimeConfig, ErrorCategory, HostBinaryRequirement,
    HostOs, ProjectReadinessReport, ProjectRuntimeConfig, RequirementReport, RuntimePluginSpec,
    RuntimeProbeReport, builtin_runtime_catalog, extract_semver_triple, normalize_runtime_id,
    version_meets_min,
};

use crate::ports::NodeHandler;

/// Segregated DIP port for probing host binaries (implemented by `blok-triggers::SystemBinaryProbe`).
pub trait HostBinaryProbe: Send + Sync {
    fn host_os(&self) -> HostOs;
    /// Runs `binary` with `args` and returns combined stdout/stderr output if found and executable.
    fn probe_version_output(&self, binary: &str, args: &[String]) -> Option<String>;
}

/// Deterministic in-memory `HostBinaryProbe` for unit/integration tests and dry-run simulations.
#[derive(Debug, Clone)]
pub struct FakeBinaryProbe {
    os: HostOs,
    outputs: BTreeMap<String, String>,
}

impl FakeBinaryProbe {
    pub fn new(os: HostOs) -> Self {
        Self {
            os,
            outputs: BTreeMap::new(),
        }
    }

    pub fn with_binary(mut self, binary: impl Into<String>, output: impl Into<String>) -> Self {
        self.outputs.insert(binary.into(), output.into());
        self
    }
}

impl HostBinaryProbe for FakeBinaryProbe {
    fn host_os(&self) -> HostOs {
        self.os
    }

    fn probe_version_output(&self, binary: &str, _args: &[String]) -> Option<String> {
        self.outputs.get(binary).cloned()
    }
}

/// Open/Closed plugin contract implemented by every modular Blok runtime (WASI, gRPC, N-API, `PyO3`, custom).
#[async_trait]
pub trait RuntimePlugin: Send + Sync {
    fn spec(&self) -> &RuntimePluginSpec;
    async fn load_handlers(
        &self,
        config: &EnabledRuntimeConfig,
    ) -> Result<Vec<Arc<dyn NodeHandler>>, BlokError>;
}

/// Non-singleton registry managing pluggable runtimes, host discovery, and fail-closed startup checks.
pub struct RuntimeManager {
    specs: BTreeMap<String, RuntimePluginSpec>,
    plugins: BTreeMap<String, Arc<dyn RuntimePlugin>>,
}

impl std::fmt::Debug for RuntimeManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuntimeManager")
            .field("specs", &self.specs.keys().collect::<Vec<_>>())
            .field("plugins", &self.plugins.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl Default for RuntimeManager {
    fn default() -> Self {
        Self::with_builtin_catalog()
    }
}

impl RuntimeManager {
    /// Creates an empty manager with zero pre-registered specs.
    pub fn empty() -> Self {
        Self {
            specs: BTreeMap::new(),
            plugins: BTreeMap::new(),
        }
    }

    /// Creates a manager seeded with the canonical built-in runtime catalog (all opt-in except native & WASI).
    pub fn with_builtin_catalog() -> Self {
        let mut mgr = Self::empty();
        for spec in builtin_runtime_catalog() {
            mgr.register_spec(spec);
        }
        mgr
    }

    /// Registers a runtime specification (for catalog discovery and CLI install hints).
    pub fn register_spec(&mut self, spec: RuntimePluginSpec) {
        self.specs.insert(spec.id.clone(), spec);
    }

    /// Registers an executable runtime plugin (also registers/updates its specification).
    pub fn register_plugin(&mut self, plugin: Arc<dyn RuntimePlugin>) {
        let spec = plugin.spec().clone();
        self.specs.insert(spec.id.clone(), spec.clone());
        self.plugins.insert(spec.id, plugin);
    }

    pub fn catalog(&self) -> Vec<&RuntimePluginSpec> {
        self.specs.values().collect()
    }

    pub fn spec(&self, runtime_id: &str) -> Option<&RuntimePluginSpec> {
        let (canonical, _) = normalize_runtime_id(runtime_id);
        self.specs.get(&canonical)
    }

    /// Probes every cataloged runtime on this machine so `blokctl init` / `blokctl runtime list`
    /// can show which languages are ready locally vs. need installation.
    pub fn discover_host_runtimes(&self, probe: &dyn HostBinaryProbe) -> Vec<RuntimeProbeReport> {
        self.specs
            .values()
            .map(|spec| probe_runtime_spec(spec, probe))
            .collect()
    }

    /// Verifies that every runtime enabled in `project` is registered and available on this host.
    pub fn check_project_readiness(
        &self,
        project: &ProjectRuntimeConfig,
        probe: &dyn HostBinaryProbe,
    ) -> ProjectReadinessReport {
        let mut custom_map: BTreeMap<String, &RuntimePluginSpec> = BTreeMap::new();
        for spec in &project.custom_plugins {
            custom_map.insert(spec.id.clone(), spec);
        }

        let mut runtimes = Vec::new();
        let mut unknown_runtimes = Vec::new();
        let mut diagnostics = Vec::new();

        for raw_id in project.enabled.keys() {
            let (canonical, warn) = normalize_runtime_id(raw_id);
            if let Some(msg) = warn {
                diagnostics.push(msg);
            }
            let spec = custom_map
                .get(&canonical)
                .copied()
                .or_else(|| self.specs.get(&canonical));
            if let Some(spec) = spec {
                runtimes.push(probe_runtime_spec(spec, probe));
            } else {
                unknown_runtimes.push(canonical);
            }
        }

        let ready = unknown_runtimes.is_empty() && runtimes.iter().all(|r| r.ready);
        ProjectReadinessReport {
            host_os: probe.host_os(),
            ready,
            runtimes,
            unknown_runtimes,
            diagnostics,
        }
    }

    /// Fail-closed startup gate: returns `missing_host_runtime` with per-OS install commands if any
    /// runtime enabled by `project` is missing or below its minimum supported version.
    pub fn assert_project_ready(
        &self,
        project: &ProjectRuntimeConfig,
        probe: &dyn HostBinaryProbe,
    ) -> Result<ProjectReadinessReport, BlokError> {
        let report = self.check_project_readiness(project, probe);
        if report.ready {
            return Ok(report);
        }
        Err(BlokError::new(
            "missing_host_runtime",
            report.format_actionable_error(),
            "runtime.manager",
            ErrorCategory::Configuration,
        )
        .with_remediation(
            "Install the missing runtime(s) listed above and re-run `blokctl doctor`.",
        ))
    }

    /// Validates host readiness first, then loads `NodeHandler`s from all enabled registered plugins.
    pub async fn bootstrap_project_handlers(
        &self,
        project: &ProjectRuntimeConfig,
        probe: &dyn HostBinaryProbe,
    ) -> Result<Vec<Arc<dyn NodeHandler>>, BlokError> {
        self.assert_project_ready(project, probe)?;
        let mut handlers = Vec::new();
        for (raw_id, cfg) in &project.enabled {
            let (canonical, _) = normalize_runtime_id(raw_id);
            let Some(plugin) = self.plugins.get(&canonical) else {
                return Err(BlokError::new(
                    "runtime_plugin_not_loaded",
                    format!(
                        "Runtime \"{canonical}\" is enabled in blok.json, but its plugin adapter is not registered in this host."
                    ),
                    &canonical,
                    ErrorCategory::Configuration,
                ));
            };
            let loaded = plugin.load_handlers(cfg).await?;
            handlers.extend(loaded);
        }
        Ok(handlers)
    }
}

fn probe_runtime_spec(spec: &RuntimePluginSpec, probe: &dyn HostBinaryProbe) -> RuntimeProbeReport {
    let os = probe.host_os();
    let requirements: Vec<RequirementReport> = spec
        .host_requirements
        .iter()
        .map(|req| probe_requirement(req, os, probe))
        .collect();
    let ready = requirements.iter().all(|r| r.outcome.is_ready());
    RuntimeProbeReport {
        runtime_id: spec.id.clone(),
        display_name: spec.display_name.clone(),
        ready,
        requirements,
    }
}

fn probe_requirement(
    req: &HostBinaryRequirement,
    os: HostOs,
    probe: &dyn HostBinaryProbe,
) -> RequirementReport {
    let outcome = match probe.probe_version_output(&req.binary, &req.version_args) {
        None => BinaryCheckOutcome::Missing,
        Some(raw) => {
            let detected =
                extract_semver_triple(&raw).map(|(maj, min, patch)| format!("{maj}.{min}.{patch}"));
            match (&req.min_version, &detected) {
                (Some(min), Some(found)) if !version_meets_min(found, min) => {
                    BinaryCheckOutcome::VersionTooOld {
                        found: found.clone(),
                        required: min.clone(),
                    }
                }
                (Some(min), None) => BinaryCheckOutcome::VersionTooOld {
                    found: "unknown".to_owned(),
                    required: min.clone(),
                },
                _ => BinaryCheckOutcome::Installed { version: detected },
            }
        }
    };
    RequirementReport {
        binary: req.binary.clone(),
        outcome,
        install_instruction: req.install_hints.for_os(os).to_owned(),
        docs_url: req.install_hints.url.clone(),
    }
}
