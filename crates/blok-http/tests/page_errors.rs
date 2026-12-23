//! What a visitor sees when no page answers (`src/page_errors.js`, BLOK-254): its decisions, run
//! by bun, which the page app's client needs anyway.
#![allow(clippy::unwrap_used)]

#[test]
fn a_failed_visit_is_tried_once_and_a_write_never() {
    let out = std::process::Command::new("bun")
        .args(["test", "./page_errors.test.js"])
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
