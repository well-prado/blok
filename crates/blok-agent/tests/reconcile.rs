//! The reconciler against a fake runtime, control plane and edge.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt as _;
use std::sync::Arc;
use std::time::Duration;

use blok_agent::AgentError;
use blok_agent::mesh::NoopMesh;
use blok_agent::reconcile::{Reconciler, ReconcilerOptions};
use blok_cloud_core::types::{CertRef, InstanceState, InstanceTarget};
use common::{Fakes, config, fakes, free_port, spec};

fn reconciler(f: &Fakes, env_dir: &std::path::Path, drain: Duration) -> Reconciler {
    let mut opts = ReconcilerOptions::new("127.0.0.1", env_dir);
    opts.drain = drain;
    Reconciler::new(
        f.0.clone(),
        f.1.clone(),
        Arc::new(NoopMesh),
        f.2.clone(),
        opts,
    )
    .unwrap()
}

async fn state_of(r: &Reconciler, id: &str) -> Option<InstanceState> {
    r.statuses()
        .await
        .into_iter()
        .find(|s| s.id == id)
        .map(|s| s.state)
}

#[tokio::test]
async fn starts_with_its_env_and_routes_once_healthy() {
    let f = fakes();
    let dir = tempfile::tempdir().unwrap();
    let env = BTreeMap::from([("DATABASE_URL".to_owned(), "postgres://x".to_owned())]);
    f.2.env.lock().unwrap().insert("ins_a".into(), env);
    let r = reconciler(&f, dir.path(), Duration::ZERO);
    let port = free_port();
    let mut cfg = config(
        1,
        vec![spec("ins_a", "rel_1", port, InstanceTarget::Running)],
        &[port],
    );
    cfg.edge.certs.push(CertRef {
        id: "crt_1".into(),
        hostnames: vec!["shop.test".into()],
        version: 1,
    });
    r.reconcile(&cfg).await;
    assert_eq!(f.0.events(), vec!["start ins_a rel_1"]);
    let file = dir.path().join("env/ins_a.env");
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "DATABASE_URL=postgres://x\n"
    );
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(state_of(&r, "ins_a").await, Some(InstanceState::Healthy));
    assert_eq!(f.1.last_upstreams(), vec![format!("127.0.0.1:{port}")]);
    let certs = f.1.applied.lock().unwrap().last().unwrap().2.clone();
    assert_eq!(
        std::fs::read_to_string(&certs[0].key_file).unwrap(),
        "key-crt_1"
    );
    assert_eq!(
        std::fs::metadata(&certs[0].key_file)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    // A second pass changes nothing.
    r.reconcile(&cfg).await;
    assert_eq!(f.0.events().len(), 1);
    assert_eq!(f.1.applied.lock().unwrap().len(), 1);
    assert_eq!(r.applied_generation().await, 1);
}

#[tokio::test]
async fn an_unhealthy_local_upstream_stays_out_of_the_edge() {
    let f = fakes();
    let dir = tempfile::tempdir().unwrap();
    let r = reconciler(&f, dir.path(), Duration::ZERO);
    let (p1, p2) = (free_port(), free_port());
    f.0.refuse.lock().unwrap().push(p2);
    let both = vec![
        spec("ins_a", "rel_1", p1, InstanceTarget::Running),
        spec("ins_b", "rel_2", p2, InstanceTarget::Running),
    ];
    r.reconcile(&config(1, both.clone(), &[p1, p2])).await;
    assert_eq!(state_of(&r, "ins_b").await, Some(InstanceState::Starting));
    assert_eq!(f.1.last_upstreams(), vec![format!("127.0.0.1:{p1}")]);
    // It comes up: the next pass routes to it.
    f.0.refuse.lock().unwrap().clear();
    r.reconcile(&config(1, both, &[p1, p2])).await;
    assert_eq!(state_of(&r, "ins_b").await, Some(InstanceState::Healthy));
    assert_eq!(f.1.last_upstreams().len(), 2);
}

#[tokio::test]
async fn a_crashed_instance_is_restarted_and_counted() {
    let f = fakes();
    let dir = tempfile::tempdir().unwrap();
    let r = reconciler(&f, dir.path(), Duration::ZERO);
    let port = free_port();
    let cfg = config(
        1,
        vec![spec("ins_a", "rel_1", port, InstanceTarget::Running)],
        &[port],
    );
    r.reconcile(&cfg).await;
    f.0.crash("ins_a");
    tokio::time::sleep(Duration::from_millis(20)).await;
    r.reconcile(&cfg).await;
    assert_eq!(f.0.events(), vec!["start ins_a rel_1", "start ins_a rel_1"]);
    let st = r.statuses().await;
    assert_eq!(st[0].restarts, 1);
    assert_eq!(st[0].state, InstanceState::Healthy);
}

#[tokio::test]
async fn a_new_env_version_refetches_the_env_and_restarts() {
    let f = fakes();
    let dir = tempfile::tempdir().unwrap();
    let r = reconciler(&f, dir.path(), Duration::ZERO);
    let port = free_port();
    let mut s = spec("ins_a", "rel_1", port, InstanceTarget::Running);
    r.reconcile(&config(1, vec![s.clone()], &[port])).await;
    f.2.env
        .lock()
        .unwrap()
        .insert("ins_a".into(), BTreeMap::from([("K".into(), "v2".into())]));
    s.env_version = 2;
    r.reconcile(&config(2, vec![s], &[port])).await;
    assert_eq!(f.2.env_fetches.lock().unwrap().len(), 2);
    assert_eq!(f.0.events().len(), 2);
    let env = f.0.instances.lock().unwrap()["ins_a"].env_file.clone();
    assert_eq!(env.as_deref(), Some("K=v2\n"));
    assert_eq!(r.statuses().await[0].restarts, 0);
}

#[tokio::test]
async fn draining_stops_after_the_drain_and_absent_stops_at_once() {
    let f = fakes();
    let dir = tempfile::tempdir().unwrap();
    let r = reconciler(&f, dir.path(), Duration::from_millis(300));
    let (p1, p2) = (free_port(), free_port());
    let a = spec("ins_a", "rel_1", p1, InstanceTarget::Running);
    let b = spec("ins_b", "rel_1", p2, InstanceTarget::Running);
    r.reconcile(&config(1, vec![a.clone(), b.clone()], &[p1, p2]))
        .await;
    let mut a_drain = a.clone();
    a_drain.state = InstanceTarget::Draining;
    let cfg2 = config(2, vec![a_drain, b.clone()], &[p2]);
    r.reconcile(&cfg2).await;
    assert_eq!(state_of(&r, "ins_a").await, Some(InstanceState::Draining));
    assert_eq!(f.1.last_upstreams(), vec![format!("127.0.0.1:{p2}")]);
    assert!(!f.0.events().contains(&"stop ins_a".to_owned()));
    tokio::time::sleep(Duration::from_millis(350)).await;
    r.reconcile(&cfg2).await;
    assert_eq!(state_of(&r, "ins_a").await, Some(InstanceState::Stopped));
    let edge_without_a = f.1.applied.lock().unwrap().last().unwrap().0;
    let stopped = f.0.event_time("stop ins_a").unwrap();
    assert!(stopped.duration_since(edge_without_a) >= Duration::from_millis(300));
    assert!(!dir.path().join("env/ins_a.env").exists());
    // ins_b leaves the config: stopped at once, gone from the inventory.
    r.reconcile(&config(3, vec![], &[])).await;
    assert!(f.0.events().contains(&"stop ins_b".to_owned()));
    assert!(r.statuses().await.iter().all(|s| s.id != "ins_b"));
}

#[tokio::test]
async fn an_edge_that_restarted_gets_its_config_again() {
    let f = fakes();
    let dir = tempfile::tempdir().unwrap();
    let r = reconciler(&f, dir.path(), Duration::ZERO);
    let port = free_port();
    let cfg = config(
        1,
        vec![spec("ins_a", "rel_1", port, InstanceTarget::Running)],
        &[port],
    );
    r.reconcile(&cfg).await;
    let applied = f.1.applied.lock().unwrap().len();
    r.reconcile(&cfg).await;
    assert_eq!(
        f.1.applied.lock().unwrap().len(),
        applied,
        "nothing changed"
    );
    f.1.restarted
        .store(true, std::sync::atomic::Ordering::SeqCst);
    r.reconcile(&cfg).await;
    assert_eq!(f.1.applied.lock().unwrap().len(), applied + 1);
}

#[tokio::test]
async fn old_images_go_once_per_config_and_never_while_something_fails() {
    let f = fakes();
    let dir = tempfile::tempdir().unwrap();
    let r = reconciler(&f, dir.path(), Duration::ZERO);
    let port = free_port();
    let mut cfg = config(
        1,
        vec![spec("ins_a", "rel_1", port, InstanceTarget::Running)],
        &[port],
    );
    cfg.instances[0].image = "apps/shop@sha256:run".into();
    let kept = |f: &Fakes| {
        let events = f.0.events().into_iter();
        events.filter(|e| e.starts_with("keep")).collect::<Vec<_>>()
    };
    // A control plane that names no images to keep: nothing is deleted.
    r.reconcile(&cfg).await;
    assert_eq!(kept(&f), Vec::<String>::new());

    cfg.keep_images = Some(vec!["sha256:back".into()]);
    r.reconcile(&cfg).await;
    r.reconcile(&cfg).await;
    assert_eq!(kept(&f), ["keep sha256:back sha256:run"]);

    // An instance that does not start: no deletion until it does.
    cfg.keep_images = Some(Vec::new());
    cfg.instances[0].env_version += 1;
    *f.2.failing.lock().unwrap() = Some(|| AgentError::Invalid("no".into()));
    r.reconcile(&cfg).await;
    assert_eq!(kept(&f).len(), 1);
    *f.2.failing.lock().unwrap() = None;
    r.reconcile(&cfg).await;
    assert_eq!(kept(&f)[1..], ["keep sha256:run"]);
}
