//! One-off commands: a job runs once with the app's environment, reports its exit code and output,
//! stays until the config drops it, and is stopped when it is dropped or runs too long.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use blok_agent::jobs::Jobs;
use blok_agent::runtime::{ProcessRuntime, Runtime};
use blok_cloud_core::types::{BuildState, JobSpec, JobStatus};

fn job(id: &str, script: &str, timeout_secs: u32) -> JobSpec {
    JobSpec {
        id: id.into(),
        app: "app_shop".into(),
        image: "apps/shop:rel_1".into(),
        argv: ["sh", "-c", script].map(str::to_owned).to_vec(),
        cpu: 0.5,
        mem_mb: 256,
        timeout_secs,
    }
}

fn jobs(dir: &Path, runtime: &Arc<ProcessRuntime>) -> (Arc<Jobs>, Arc<common::FakeControl>) {
    let control = Arc::new(common::FakeControl::default());
    let env = [("GREETING".to_owned(), "hello".to_owned())].into();
    control.env.lock().unwrap().insert("job_1".into(), env);
    let runtime: Arc<dyn Runtime> = runtime.clone();
    let made = Jobs::new(runtime, control.clone(), dir.join("jobs"));
    (Arc::new(made), control)
}

fn runtime(dir: &Path) -> Arc<ProcessRuntime> {
    let made = ProcessRuntime::new(vec!["true".into()], dir).unwrap();
    Arc::new(made.with_stop_timeout(Duration::from_millis(200)))
}

async fn until(jobs: &Jobs, id: &str, done: impl Fn(&JobStatus) -> bool) -> JobStatus {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let status = jobs.statuses().into_iter().find(|s| s.id == id).unwrap();
        if done(&status) {
            return status;
        }
        assert!(Instant::now() < deadline, "job {id} still {status:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn ended(s: &JobStatus) -> bool {
    matches!(s.state, BuildState::Succeeded | BuildState::Failed)
}

#[tokio::test]
async fn a_job_runs_once_and_reports_its_end() {
    let tmp = tempfile::tempdir().unwrap();
    let rt = runtime(tmp.path());
    let (jobs, control) = jobs(tmp.path(), &rt);
    let spec = job("job_1", "echo $GREETING; echo x >> ran; exit 3", 60);
    jobs.sync(std::slice::from_ref(&spec));
    let status = until(&jobs, "job_1", ended).await;
    assert_eq!(
        (status.state, status.exit_code),
        (BuildState::Failed, Some(3))
    );
    let text: Vec<&str> = status.lines.iter().map(|l| l.text.as_str()).collect();
    assert_eq!(text, ["hello"]);
    assert!(!tmp.path().join("jobs/job_1.env").exists(), "env removed");

    // A new generation, or an agent that starts again on the same runtime, does not run it again.
    jobs.sync(std::slice::from_ref(&spec));
    let again = Arc::new(Jobs::new(
        rt.clone(),
        control.clone(),
        tmp.path().join("jobs"),
    ));
    again.sync(&[spec]);
    assert_eq!(until(&again, "job_1", ended).await.exit_code, Some(3));
    let ran = std::fs::read_to_string(tmp.path().join("ran")).unwrap();
    assert_eq!(ran, "x\n");
    assert_eq!(control.env_fetches.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_job_too_long_or_dropped_is_stopped() {
    let tmp = tempfile::tempdir().unwrap();
    let rt = runtime(tmp.path());
    let (jobs, _) = jobs(tmp.path(), &rt);
    jobs.sync(&[job("job_1", "sleep 60", 1)]);
    let status = until(&jobs, "job_1", ended).await;
    assert_eq!(
        (status.state, status.exit_code),
        (BuildState::Failed, Some(137))
    );

    jobs.sync(&[job("job_2", "sleep 60", 60)]);
    until(&jobs, "job_2", |s| s.state == BuildState::Running).await;
    jobs.sync(&[]);
    assert!(jobs.statuses().is_empty());
    let deadline = Instant::now() + Duration::from_secs(10);
    while !rt.list_jobs().await.unwrap().is_empty() {
        assert!(Instant::now() < deadline, "the dropped job still runs");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn a_command_that_cannot_start_fails_with_why() {
    let tmp = tempfile::tempdir().unwrap();
    let (jobs, _) = jobs(tmp.path(), &runtime(tmp.path()));
    let mut spec = job("job_1", "", 60);
    spec.argv = vec!["no-such-program-here".into()];
    jobs.sync(&[spec]);
    let status = until(&jobs, "job_1", ended).await;
    assert_eq!(status.exit_code, None);
    assert!(status.error.unwrap().contains("no-such-program-here"));
}
