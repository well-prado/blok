//! The last `blokctl test` of each node and workflow, for Studio's catalog of blocks (BLOK-438):
//! when it ran, what failed and the digest of the node's files, so an edit shows it as stale.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use blok_registry::compute_digest;
use serde::{Deserialize, Serialize};

use crate::commands::node_test::TestReport;
use crate::commands::prove::node_digest;
use crate::commands::workflow_test::workflow_test_path;
use crate::project::LoadedProject;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TestRun {
    pub(crate) at_ms: u64,
    pub(crate) failed: Vec<String>,
    /// Of the folder the node is in, or of the workflow's file and its test, as they were.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) digest: Option<String>,
}

/// In `.blok/build`, which every project's `.gitignore` leaves out.
fn path(project_dir: &Path) -> PathBuf {
    project_dir.join(".blok/build/tests.json")
}

/// The runs recorded, by node or workflow id; none when the file is missing or unreadable.
pub(crate) fn read(project_dir: &Path) -> BTreeMap<String, TestRun> {
    let text = std::fs::read_to_string(path(project_dir)).unwrap_or_default();
    serde_json::from_str(&text).unwrap_or_default()
}

/// What a node or a workflow is now, to tell whether its last test still speaks of it.
pub(crate) fn digest_of(loaded: &LoadedProject, id: &str) -> Option<String> {
    if let Some(contract) = loaded.contract_paths.get(id) {
        let digest = node_digest(contract.parent()?).ok()?;
        return Some(digest.to_string());
    }
    let path = loaded.workflow_paths.get(id)?;
    let mut text = std::fs::read(path).ok()?;
    text.extend(std::fs::read(workflow_test_path(path)?).unwrap_or_default());
    Some(compute_digest(&text).to_string())
}

/// Records `report` over what was there. The tests' answer does not depend on it, so a folder
/// that cannot be written only leaves Studio without it.
pub(crate) fn write(project_dir: &Path, loaded: &LoadedProject, report: &TestReport) {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    let at_ms = since.map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    let mut runs = read(project_dir);
    for file in &report.files {
        let digest = digest_of(loaded, &file.node);
        let failed = file.cases.iter().filter(|case| !case.ok);
        let run = TestRun {
            at_ms,
            failed: failed.map(|case| case.name.clone()).collect(),
            digest,
        };
        runs.insert(file.node.clone(), run);
    }
    let path = path(project_dir);
    if let Some(folder) = path.parent()
        && std::fs::create_dir_all(folder).is_ok()
        && let Ok(text) = serde_json::to_string_pretty(&runs)
    {
        let _unwritten = std::fs::write(path, text);
    }
}
