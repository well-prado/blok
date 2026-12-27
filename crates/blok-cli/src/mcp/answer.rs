//! `blokctl mcp answer`: runs one workflow of a draft once, on a request read from stdin, with the
//! connections, rows and fake service that came with it. The server runs it as a child, so a node
//! that hangs or prints is a process to end, not the server's own.

use std::collections::BTreeMap;
use std::io::Read as _;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::Answer;
use crate::commands::node_test::{BenchSite, SetupStatement, test_workers};
use crate::commands::node_test_http::{FakeResponse, with_fake_http};
use crate::commands::workflow_test::{
    TestRequest, WorkflowTestCase, WorkflowTestFile, answer_once,
};
use crate::draft::refused;
use crate::project::{BlokProjectConfig, cli_io};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Ask {
    pub(super) workflow: String,
    #[serde(default)]
    pub(super) request: TestRequest,
    #[serde(default)]
    pub(super) connections: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(default)]
    pub(super) http: Vec<FakeResponse>,
    #[serde(default)]
    pub(super) setup: Vec<SetupStatement>,
}

pub(super) async fn from_stdin(project_dir: &Path) -> Answer {
    let mut raw = String::new();
    std::io::stdin()
        .read_to_string(&mut raw)
        .map_err(|e| cli_io("read the request", &e))?;
    let ask: Ask =
        serde_json::from_str(&raw).map_err(|e| refused("invalid_request", e.to_string()))?;
    let file = WorkflowTestFile {
        connections: ask.connections,
        setup: ask.setup,
        http: ask.http,
        // In a case, so the fake service's address is written in it too.
        cases: vec![WorkflowTestCase {
            request: ask.request,
            ..WorkflowTestCase::default()
        }],
        ..WorkflowTestFile::default()
    };
    let (file, _fake_http) = with_fake_http(file).await?;
    let request = file
        .cases
        .first()
        .map(|c| c.request.clone())
        .unwrap_or_default();
    let project = BlokProjectConfig::load(project_dir)?;
    let workers = test_workers();
    let site = BenchSite {
        dir: project_dir,
        project: &project,
        workers: &workers,
        database: None,
        live: crate::commands::live_report::Live::default(),
        secrets: None,
    };
    let said = answer_once(&site, &ask.workflow, &file, &request).await?;
    Ok(format!("{said}\n"))
}
