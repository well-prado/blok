//! The ledger: generation fencing and recovery from a torn or lost write.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use blok_agent::AgentError;
use blok_agent::ledger::{Ledger, Stored};
use blok_cloud_core::types::InstanceTarget;
use common::{config, spec};

#[test]
fn stores_newer_and_refuses_lower_generations() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = Ledger::open(dir.path()).unwrap();
    assert_eq!(ledger.generation(), 0);
    let c5 = config(
        5,
        vec![spec("ins_a", "rel_1", 20001, InstanceTarget::Running)],
        &[20001],
    );
    assert_eq!(ledger.store(&c5).unwrap(), Stored::Newer);
    assert_eq!(ledger.store(&c5).unwrap(), Stored::Same);
    let c3 = config(3, vec![], &[]);
    match ledger.store(&c3) {
        Err(AgentError::Stale {
            offered: 3,
            current: 5,
        }) => {}
        other => panic!("expected Stale, got {other:?}"),
    }
    // Same generation, other content: refused too.
    assert!(ledger.store(&config(5, vec![], &[])).is_err());
    assert_eq!(ledger.current().unwrap(), c5);
    // Reopened, the ledger still holds 5 and still refuses 3.
    let reopened = Ledger::open(dir.path()).unwrap();
    assert_eq!(reopened.generation(), 5);
    assert!(reopened.store(&c3).is_err());
    assert_eq!(
        reopened.store(&config(6, vec![], &[])).unwrap(),
        Stored::Newer
    );
}

#[test]
fn a_torn_copy_falls_back_to_the_other() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = Ledger::open(dir.path()).unwrap();
    ledger.store(&config(7, vec![], &[])).unwrap();
    let [a, b] = ledger.copy_paths().clone();
    // A write torn halfway through copy a.
    let bytes = std::fs::read(&a).unwrap();
    std::fs::write(&a, &bytes[..bytes.len() / 2]).unwrap();
    assert_eq!(Ledger::open(dir.path()).unwrap().generation(), 7);
    // Copy b lost, copy a garbage with a valid shape but a wrong checksum.
    std::fs::remove_file(&b).unwrap();
    let forged = String::from_utf8(bytes.clone())
        .unwrap()
        .replace("\"generation\":7", "\"generation\":9");
    std::fs::write(&a, forged).unwrap();
    assert_eq!(Ledger::open(dir.path()).unwrap().generation(), 0);
}

#[test]
fn a_crash_between_the_copies_keeps_the_newest_valid_one() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = Ledger::open(dir.path()).unwrap();
    ledger.store(&config(1, vec![], &[])).unwrap();
    let old_b = std::fs::read(&ledger.copy_paths()[1]).unwrap();
    ledger.store(&config(2, vec![], &[])).unwrap();
    // As if the agent died after renaming copy a and before copy b: b still holds generation 1.
    std::fs::write(&ledger.copy_paths()[1], old_b).unwrap();
    // A leftover temporary file is ignored.
    std::fs::write(dir.path().join(".host-config.a.json.tmp.1"), b"{").unwrap();
    let reopened = Ledger::open(dir.path()).unwrap();
    assert_eq!(reopened.generation(), 2);
}

#[test]
fn copies_are_private() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let ledger = Ledger::open(dir.path()).unwrap();
    ledger.store(&config(1, vec![], &[])).unwrap();
    for p in ledger.copy_paths() {
        assert_eq!(
            std::fs::metadata(p).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
