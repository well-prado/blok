//! A host that restarts while the control plane is away starts its apps from the sealed copies it kept.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use blok_agent::AgentError;
use blok_agent::mesh::NoopMesh;
use blok_agent::reconcile::{Reconciler, ReconcilerOptions};
use blok_agent::saved::{Saved, Seal, SystemdCreds};
use blok_cloud_core::types::{CertRef, HostConfig, InstanceTarget};
use common::{FakeControl, FakeSeal, Fakes, config, fakes, free_port, spec};

const AWAY: fn() -> AgentError = || AgentError::Unreachable("connection refused".into());
const REFUSED: fn() -> AgentError = || AgentError::Control("answered 401".into());

/// The agent after a boot: nothing runs, `/run` is empty, the data folder is as it was.
fn boot(control: &Arc<FakeControl>, data: &Path) -> (Reconciler, Fakes, tempfile::TempDir) {
    let run = tempfile::tempdir().unwrap();
    let f = (fakes().0, fakes().1, control.clone());
    let mut opts = ReconcilerOptions::new("127.0.0.1", run.path());
    opts.drain = Duration::ZERO;
    let mesh = Arc::new(NoopMesh);
    let r = Reconciler::new(f.0.clone(), f.1.clone(), mesh, f.2.clone(), opts).unwrap();
    let saved = Saved::new(data.join("saved"), Arc::new(FakeSeal));
    (r.with_saved(saved), f, run)
}

fn two_apps() -> HostConfig {
    let (a, b) = (free_port(), free_port());
    let specs = vec![
        spec("ins_a", "rel_1", a, InstanceTarget::Running),
        spec("ins_b", "rel_1", b, InstanceTarget::Running),
    ];
    let mut cfg = config(1, specs, &[a]);
    cfg.edge.certs.push(CertRef {
        id: "crt_1".into(),
        hostnames: vec!["shop.test".into()],
        version: 1,
    });
    cfg
}

fn control() -> Arc<FakeControl> {
    let control = Arc::new(FakeControl::default());
    let env = BTreeMap::from([("SECRET".to_owned(), "s3cret".to_owned())]);
    control.env.lock().unwrap().insert("ins_a".into(), env);
    control
}

fn saved_names(data: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(data.join("saved"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn apps_and_certificates_come_back_without_the_control_plane() {
    let (control, data, cfg) = (control(), tempfile::tempdir().unwrap(), two_apps());
    boot(&control, data.path()).0.reconcile(&cfg).await;
    assert_eq!(
        saved_names(data.path()),
        ["cert.crt_1.1", "env.ins_a.1", "env.ins_b.1"]
    );
    let kept = std::fs::read(data.path().join("saved/env.ins_a.1")).unwrap();
    assert!(!String::from_utf8_lossy(&kept).contains("s3cret"));

    *control.failing.lock().unwrap() = Some(AWAY);
    control.env_fetches.lock().unwrap().clear();
    let (r, f, _run) = boot(&control, data.path());
    r.reconcile(&cfg).await;
    assert_eq!(r.last_error().await, None);
    let env = f.0.instances.lock().unwrap()["ins_a"].env_file.clone();
    assert_eq!(env.as_deref(), Some("SECRET=s3cret\n"));
    let edge = f.1.applied.lock().unwrap().last().unwrap().2.clone();
    let key = std::fs::read_to_string(&edge[0].key_file).unwrap();
    assert_eq!(key, "key-crt_1");
    // One request found out it is away; the second app did not wait for another.
    assert_eq!(control.env_fetches.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn an_old_copy_or_a_refusal_starts_nothing() {
    let (control, data, mut cfg) = (control(), tempfile::tempdir().unwrap(), two_apps());
    boot(&control, data.path()).0.reconcile(&cfg).await;

    *control.failing.lock().unwrap() = Some(REFUSED);
    let (r, f, _run) = boot(&control, data.path());
    r.reconcile(&cfg).await;
    assert_eq!(f.0.events(), Vec::<String>::new());

    *control.failing.lock().unwrap() = Some(AWAY);
    cfg.instances[0].env_version = 2;
    let (r, f, _run) = boot(&control, data.path());
    r.reconcile(&cfg).await;
    assert_eq!(f.0.events(), ["start ins_b rel_1"]);
    assert!(r.last_error().await.unwrap().contains("no copy"));
}

#[tokio::test]
async fn copies_leave_with_their_app() {
    let (control, data, mut cfg) = (control(), tempfile::tempdir().unwrap(), two_apps());
    let (r, _f, _run) = boot(&control, data.path());
    r.reconcile(&cfg).await;
    cfg.instances.remove(0);
    cfg.edge.certs.clear();
    r.reconcile(&cfg).await;
    assert_eq!(saved_names(data.path()), ["env.ins_b.1"]);
}

#[tokio::test]
#[ignore = "needs root and systemd-creds"]
async fn systemd_seals_for_this_host() {
    let plain = vec![b'x'; 200_000];
    let sealed = SystemdCreds.seal("env.ins_a.1", &plain).await.unwrap();
    assert!(!sealed.windows(8).any(|w| w == b"xxxxxxxx"));
    assert_eq!(
        SystemdCreds.open("env.ins_a.1", &sealed).await.unwrap(),
        plain
    );
    let other = SystemdCreds.open("env.ins_b.1", &sealed).await.unwrap_err();
    assert!(other.to_string().contains("does not match"), "{other}");
}
