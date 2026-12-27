//! `blokctl prove` (ADR 0043): runs the prover a node's contract names on its spec, in a fresh
//! folder, accepts only theorems proved from the prover's standard axioms (or ones the contract
//! lists), checks the node's properties on the real handler, and writes the receipt to `blok.lock`.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use blok_domain::{BlokError, ErrorCategory, NodeProof};
use blok_registry::{BlokLockfile, LockedProof, compute_digest};
use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::commands::live_report::Live;
use crate::commands::node_properties::PropertyRun;
use crate::commands::node_test::cmd_test;
use crate::project::{LoadedProject, cli_io, load_project_units};

/// Axioms every Lean proof may rest on: those of Lean's own logic.
const LEAN_AXIOMS: &[&str] = &["propext", "Classical.choice", "Quot.sound"];

/// Lines a Lean spec may not hold: commands that print or run code at check time (and could fake
/// the prover's verdict), foreign code, or the metaprogramming library.
const LEAN_FORBIDDEN: &[&str] = &[
    "import Lean",
    "#eval",
    "#print",
    "#exit",
    "run_cmd",
    "run_elab",
    "run_meta",
    "elab ",
    "macro ",
    "macro_rules",
    "syntax ",
    "initialize",
    "builtin_initialize",
    "@[extern",
    "@[implemented_by",
    "unsafe ",
];

/// One node to prove: its id, contract and folder.
struct Target<'a> {
    id: &'a str,
    proof: &'a NodeProof,
    folder: &'a Path,
}

/// What the prover said of one node.
#[derive(Debug, Serialize)]
struct Proved {
    node: String,
    ok: bool,
    theorems: usize,
    /// The prover and its version.
    #[serde(skip_serializing_if = "Option::is_none")]
    prover: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
}

/// How `blokctl prove` runs and answers.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProveHow<'a> {
    pub update: bool,
    pub as_json: bool,
    pub database: Option<&'a str>,
    pub live: Live,
}

/// `blokctl prove [<node>...] [--update] [--json]`.
pub async fn cmd_prove(
    project_dir: &Path,
    filters: &[String],
    how: ProveHow<'_>,
) -> Result<String, BlokError> {
    let loaded = load_project_units(project_dir)?;
    let lock_path = project_dir.join("blok.lock");
    let mut lock = BlokLockfile::load_or_default(&lock_path)?;
    let targets = targets(&loaded, filters);
    if targets.is_empty() {
        return Err(BlokError::invalid_input(
            "No node declares a \"proof\" in its contract (or none matches the filters).",
            "cli.prove",
        ));
    }
    how.live.tell("start", json!({ "total": targets.len() }));
    let mut proofs = Vec::new();
    for target in &targets {
        how.live.tell("file", json!({ "node": target.id }));
        let prior = lock.proofs.get(target.id);
        let proved = match prove_node(project_dir, target, prior, how).await {
            Ok(receipt) => {
                let proved = Proved {
                    node: target.id.to_owned(),
                    ok: true,
                    theorems: receipt.theorems.len(),
                    prover: Some(receipt.version.clone()),
                    message: None,
                };
                lock.proofs.insert(target.id.to_owned(), receipt);
                proved
            }
            Err(reason) => Proved {
                node: target.id.to_owned(),
                ok: false,
                theorems: target.proof.theorems.len(),
                prover: None,
                message: Some(reason),
            },
        };
        how.live.tell("proof", json!({ "proof": proved }));
        proofs.push(proved);
    }
    let failed = proofs.iter().filter(|proved| !proved.ok).count();
    let report = json!({ "passed": proofs.len() - failed, "failed": failed, "proofs": proofs });
    let text = if how.as_json {
        serde_json::to_string_pretty(&report).unwrap_or_default()
    } else {
        render(&proofs)
    };
    if failed > 0 {
        return Err(BlokError::new(
            "node_proof_failed",
            format!(
                "{failed} of {} proved node(s) failed.\n{text}",
                targets.len()
            ),
            "cli.prove",
            ErrorCategory::Validation,
        )
        .with_details(report));
    }
    lock.save(&lock_path)?;
    if how.as_json {
        return Ok(text);
    }
    Ok(format!("{text}Receipts written to blok.lock."))
}

fn render(proofs: &[Proved]) -> String {
    let mut out = String::new();
    for proved in proofs {
        let _ = match (&proved.prover, &proved.message) {
            (Some(prover), _) => writeln!(
                out,
                "ok   {}: {} theorem(s) accepted by {prover}",
                proved.node, proved.theorems
            ),
            (None, why) => writeln!(
                out,
                "FAIL {}: {}",
                proved.node,
                why.as_deref().unwrap_or_default()
            ),
        };
    }
    out
}

fn targets<'a>(loaded: &'a LoadedProject, filters: &[String]) -> Vec<Target<'a>> {
    loaded
        .contracts
        .iter()
        .filter(|(id, _)| filters.is_empty() || filters.iter().any(|f| id.contains(f.as_str())))
        .filter_map(|(id, contract)| {
            let proof = contract.proof.as_ref()?;
            let folder = loaded.contract_paths.get(id)?.parent()?;
            Some(Target { id, proof, folder })
        })
        .collect()
}

/// The receipt of one node, or why it was refused.
async fn prove_node(
    project_dir: &Path,
    target: &Target<'_>,
    prior: Option<&LockedProof>,
    how: ProveHow<'_>,
) -> Result<LockedProof, String> {
    let proof = target.proof;
    let spec_path = target.folder.join(&proof.spec);
    let spec = std::fs::read_to_string(&spec_path)
        .map_err(|e| format!("cannot read {}: {e}", spec_path.display()))?;
    let spec_digest = compute_digest(spec.as_bytes());
    if let Some(prior) = prior
        && !how.update
    {
        let named: std::collections::BTreeSet<&String> = proof.theorems.iter().collect();
        let same_theorems = prior.theorems.keys().eq(named);
        if prior.spec != spec_digest || !same_theorems {
            return Err(
                "the spec or its theorems changed since the receipt in blok.lock: review the \
                 change (a weaker claim proves less), then run `blokctl prove --update`"
                    .to_owned(),
            );
        }
    }
    let forbidden = forbidden_lines(&spec);
    if !forbidden.is_empty() {
        return Err(format!("the spec may not hold {}", forbidden.join(", ")));
    }
    let (version, theorems) = run_lean(&spec, proof)?;
    let allowed =
        |axiom: &String| LEAN_AXIOMS.contains(&axiom.as_str()) || proof.axioms.contains(axiom);
    for (theorem, axioms) in &theorems {
        if axioms.iter().any(|a| a == "sorryAx") {
            return Err(format!("{theorem} has a hole (`sorry`): it is not proved"));
        }
        if let Some(extra) = axioms.iter().find(|a| !allowed(a)) {
            return Err(format!(
                "{theorem} rests on the axiom {extra}; list it in the contract's proof \
                 \"axioms\" only if it is meant"
            ));
        }
    }
    let run = PropertyRun::default();
    cmd_test(
        project_dir,
        &[target.id.to_owned()],
        false,
        Some(run),
        how.database,
    )
    .await
    .map_err(|e| format!("its properties do not hold on the handler: {}", e.message))?;
    Ok(LockedProof {
        prover: proof.prover.clone(),
        version,
        spec: spec_digest,
        node: node_digest(target.folder).map_err(|e| e.message)?,
        theorems,
    })
}

fn forbidden_lines(spec: &str) -> Vec<String> {
    LEAN_FORBIDDEN
        .iter()
        .filter(|word| {
            spec.lines().any(|line| {
                if word.starts_with('@') {
                    line.contains(**word)
                } else {
                    line.trim_start().starts_with(**word)
                }
            })
        })
        .map(|word| format!("`{}`", word.trim()))
        .collect()
}

/// Checks the spec with `lean` (or `$BLOK_LEAN`) in a fresh folder, with a `#print axioms` for
/// each theorem after it; returns the prover's version and each theorem's axioms.
fn run_lean(
    spec: &str,
    proof: &NodeProof,
) -> Result<(String, BTreeMap<String, Vec<String>>), String> {
    let lean = std::env::var("BLOK_LEAN").unwrap_or_else(|_| "lean".to_owned());
    let version = std::process::Command::new(&lean)
        .arg("--version")
        .output()
        .map_err(|e| {
            format!("cannot run `{lean}` ({e}); install Lean 4 (elan) or set BLOK_LEAN")
        })?;
    let version = String::from_utf8_lossy(&version.stdout)
        .lines()
        .next()
        .unwrap_or("lean")
        .trim()
        .to_owned();
    let dir = scratch_dir().map_err(|e| e.message)?;
    let mut text = format!("{spec}\n");
    for theorem in &proof.theorems {
        let _ = writeln!(text, "#print axioms {theorem}");
    }
    let file = dir.join("Spec.lean");
    std::fs::write(&file, text).map_err(|e| format!("cannot write the spec copy: {e}"))?;
    let output = std::process::Command::new(&lean)
        .arg(&file)
        .current_dir(&dir)
        .output()
        .map_err(|e| format!("cannot run `{lean}`: {e}"));
    let _ = std::fs::remove_dir_all(&dir);
    let output = output?;
    let printed = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    if !output.status.success() {
        return Err(format!("Lean refused the spec:\n{}", tail(&printed, 30)));
    }
    let axioms = parse_axioms(&printed);
    let mut theorems = BTreeMap::new();
    for theorem in &proof.theorems {
        let Some(found) = axioms.get(theorem.as_str()) else {
            return Err(format!("Lean did not report the theorem {theorem}"));
        };
        theorems.insert(theorem.clone(), found.clone());
    }
    Ok((version, theorems))
}

/// `'T' depends on axioms: [a, b]` and `'T' does not depend on any axioms`, the last line for
/// each name winning (the appended `#print axioms` come last).
fn parse_axioms(printed: &str) -> BTreeMap<&str, Vec<String>> {
    let mut out = BTreeMap::new();
    for line in printed.lines() {
        let Some(rest) = line.strip_prefix('\'') else {
            continue;
        };
        if let Some((name, list)) = rest.split_once("' depends on axioms: [") {
            let list = list.trim_end().trim_end_matches(']');
            let axioms = list
                .split(',')
                .map(str::trim)
                .filter(|a| !a.is_empty())
                .map(str::to_owned)
                .collect();
            out.insert(name, axioms);
        } else if let Some(name) = rest.strip_suffix("' does not depend on any axioms") {
            out.insert(name, Vec::new());
        }
    }
    out
}

fn tail(text: &str, lines: usize) -> String {
    let all: Vec<&str> = text.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

fn scratch_dir() -> Result<std::path::PathBuf, BlokError> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("blok-prove-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| cli_io("create the prover's folder", &e))?;
    Ok(dir)
}

/// Digest of the node's files outside `proofs/`, by relative path, so a change to the contract,
/// the handler or its test shows the receipt is stale.
pub fn node_digest(folder: &Path) -> Result<blok_domain::Sha256Digest, BlokError> {
    let mut files = Vec::new();
    collect(folder, folder, &mut files)?;
    files.sort();
    let mut hasher = Sha256::new();
    for relative in files {
        let bytes =
            std::fs::read(folder.join(&relative)).map_err(|e| cli_io("read node file", &e))?;
        hasher.update(relative.as_bytes());
        hasher.update([0]);
        hasher.update(&bytes);
        hasher.update([0]);
    }
    let raw: [u8; 32] = hasher.finalize().into();
    Ok(blok_domain::Sha256Digest::from_bytes(raw))
}

fn collect(root: &Path, dir: &Path, out: &mut Vec<String>) -> Result<(), BlokError> {
    let entries = std::fs::read_dir(dir).map_err(|e| cli_io("read node folder", &e))?;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(relative) = path.strip_prefix(root) else {
            continue;
        };
        let relative = relative.to_string_lossy().replace('\\', "/");
        if relative == "proofs" {
            continue;
        }
        if path.is_dir() {
            collect(root, &path, out)?;
        } else {
            out.push(relative);
        }
    }
    Ok(())
}

/// `blokctl check` warnings: a proved node with no receipt, or whose spec or files changed
/// after it.
pub fn proof_warnings(project_dir: &Path, loaded: &LoadedProject) -> Vec<String> {
    let lock = BlokLockfile::load_or_default(&project_dir.join("blok.lock")).unwrap_or_default();
    let mut out = Vec::new();
    for target in targets(loaded, &[]) {
        let Some(receipt) = lock.proofs.get(target.id) else {
            out.push(format!(
                "{} declares a proof with no receipt in blok.lock",
                target.id
            ));
            continue;
        };
        let spec = std::fs::read(target.folder.join(&target.proof.spec))
            .map(|bytes| compute_digest(&bytes))
            .ok();
        if spec.as_ref() != Some(&receipt.spec) {
            out.push(format!(
                "{}: its proof's spec changed after the receipt",
                target.id
            ));
        }
        if node_digest(target.folder).ok().as_ref() != Some(&receipt.node) {
            out.push(format!("{}: the node changed after its proof", target.id));
        }
    }
    out
}
