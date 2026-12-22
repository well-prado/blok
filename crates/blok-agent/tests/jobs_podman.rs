//! One-off commands on real Podman: `cargo test -p blok-agent --test jobs_podman -- --ignored`, as
//! root, with the image named by `BLOK_TEST_JOB_IMAGE` (with `sh`, `dd` and `mkdir`, a
//! writable `/srv` and `VOLUME /data`) on the host.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use blok_agent::jobs::Jobs;
use blok_agent::runtime::{PodmanRuntime, Runtime};
use blok_cloud_core::types::{BuildState, JobSpec, JobStatus};

const FILES: &str =
    "i=0; while true; do i=$((i+1)); dd if=/dev/zero of=/srv/f$i bs=1M count=100; done";
const VOLUME: &str = "dd if=/dev/zero of=/data/big bs=1M count=1000";

/// A new id every run: Podman may still hold an address of a network that had the same name.
fn id(what: &str) -> String {
    format!("disk_{}_{what}", std::process::id())
}

fn job(id: &str, script: &str) -> JobSpec {
    JobSpec {
        id: id.into(),
        app: "app_shop".into(),
        image: std::env::var("BLOK_TEST_JOB_IMAGE").expect("BLOK_TEST_JOB_IMAGE"),
        argv: ["sh", "-c", script].map(str::to_owned).to_vec(),
        cpu: 1.0,
        mem_mb: 256,
        timeout_secs: 90,
    }
}

async fn end_of(jobs: &Jobs, id: &str) -> JobStatus {
    let deadline = Instant::now() + Duration::from_mins(2);
    loop {
        let status = jobs.statuses().into_iter().find(|s| s.id == id).unwrap();
        if matches!(status.state, BuildState::Succeeded | BuildState::Failed) {
            return status;
        }
        assert!(Instant::now() < deadline, "job {id} still {status:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// A container or a network of this test's jobs.
fn left_behind() -> bool {
    [["ps", "--all"], ["network", "ls"]].iter().any(|what| {
        let out = Command::new("podman").args(what).output().unwrap();
        String::from_utf8_lossy(&out.stdout).contains(&format!("blok-{}", id("")))
    })
}

#[tokio::test]
#[ignore = "needs root and Podman"]
async fn a_job_cannot_fill_the_disk() {
    let tmp = tempfile::tempdir().unwrap();
    let runtime: Arc<dyn Runtime> = Arc::new(PodmanRuntime::default());
    let control = Arc::new(common::FakeControl::default());
    let made = Jobs::new(runtime, control, tmp.path().join("jobs"));
    let jobs = Arc::new(made);
    let started = Instant::now();
    jobs.sync(&[
        job(
            &id("ok"),
            "mkdir -p /srv/.blok && dd if=/dev/zero of=/srv/.blok/x bs=1M count=50",
        ),
        job(&id("file"), "dd if=/dev/zero of=/srv/big bs=1M count=1500"),
        job(&id("files"), FILES),
        job(&id("volume"), VOLUME),
    ]);
    let ok = end_of(&jobs, &id("ok")).await;
    assert_eq!((ok.exit_code, ok.error), (Some(0), None));
    let file = end_of(&jobs, &id("file")).await;
    assert_eq!(file.state, BuildState::Failed, "{file:?}");
    let volume = end_of(&jobs, &id("volume")).await;
    assert_eq!(volume.state, BuildState::Failed, "{volume:?}");
    let many = end_of(&jobs, &id("files")).await;
    assert_eq!(many.state, BuildState::Failed);
    assert!(many.error.unwrap().contains("1 GiB"));
    println!("disk_files ended after {:?}", started.elapsed());
    jobs.sync(&[]);
    let deadline = Instant::now() + Duration::from_mins(1);
    while left_behind() {
        assert!(Instant::now() < deadline, "jobs left behind");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}
