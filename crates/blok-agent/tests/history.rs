//! What an instance wrote is found after the deploy that replaced it (CLOUD-491).

mod common;

use std::collections::BTreeSet;
use std::time::Duration;

use blok_agent::history::{History, live_dir};
use blok_agent::runtime::{ProcessRuntime, Runtime};
use blok_cloud_core::types::{HistoryQuery, InstanceTarget};
use common::spec;

#[tokio::test]
async fn a_deploy_keeps_the_lines_of_the_release_before() -> blok_agent::Result<()> {
    let dir = tempfile::tempdir()?;
    let logs = dir.path().join("logs");
    let history = History::with_cap(&logs, 1 << 30)?;
    let script = dir.path().join("app.sh");
    std::fs::write(
        &script,
        "echo hello from $1\necho oops from $1 >&2\nexec sleep 60\n",
    )?;
    let command = ["sh", &script.to_string_lossy(), "{release}"].map(str::to_owned);
    let runtime = ProcessRuntime::new(command.to_vec(), dir.path())?.with_live(live_dir(&logs));

    let query = HistoryQuery {
        app: "app_shop".into(),
        from: "2020-01-01T00:00:00Z".into(),
        to: "2100-01-01T00:00:00Z".into(),
        q: String::new(),
        warn: false,
        limit: 100,
    };
    let running = InstanceTarget::Running;
    runtime
        .start(&spec("ins_1", "rel_1", 20_001, running), "127.0.0.1", None)
        .await?;
    // The first release's lines are written before it is replaced.
    while runtime.logs("ins_1", 10).await?.len() < 2 {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    runtime
        .start(&spec("ins_2", "rel_2", 20_002, running), "127.0.0.1", None)
        .await?;
    runtime.stop("ins_1").await?;
    while runtime.logs("ins_2", 10).await?.len() < 2 {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    history.collect(Some(&BTreeSet::from(["ins_2".to_owned()])))?;

    let page = history.page(&query)?;
    let mut lines: Vec<String> = (page.lines.iter())
        .map(|l| format!("{} {} {}", l.replica, l.stream, l.text))
        .collect();
    lines.sort();
    let wrote = |instance: &str, release: &str| {
        [
            format!("{instance} stderr oops from {release}"),
            format!("{instance} stdout hello from {release}"),
        ]
    };
    assert_eq!(
        lines,
        [wrote("ins_1", "rel_1"), wrote("ins_2", "rel_2")].concat()
    );
    runtime.stop("ins_2").await
}
