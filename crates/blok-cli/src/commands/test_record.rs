//! The last `blokctl test` of each node and workflow, for Studio's catalog of blocks (BLOK-438):
//! when it ran, what failed and the digest of the node's files, so an edit shows it as stale.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::commands::node_test::TestReport;
use crate::commands::prove::node_digest;
use crate::project::LoadedProject;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TestRun {
    pub(crate) at_ms: u64,
    pub(crate) failed: Vec<String>,
    /// Of the folder the node is in, as it was; none for a workflow.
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

/// Records `report` over what was there. The tests' answer does not depend on it, so a folder
/// that cannot be written only leaves Studio without it.
pub(crate) fn write(project_dir: &Path, loaded: &LoadedProject, report: &TestReport) {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    let at_ms = since.map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    let mut runs = read(project_dir);
    for file in &report.files {
        let folder = loaded.contract_paths.get(&file.node);
        let digest = folder.and_then(|path| node_digest(path.parent()?).ok());
        let failed = file.cases.iter().filter(|case| !case.ok);
        let run = TestRun {
            at_ms,
            failed: failed.map(|case| case.name.clone()).collect(),
            digest: digest.map(|digest| digest.to_string()),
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
