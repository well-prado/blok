//! ADR 0042, Rust: a handler using the `uuid` crate builds only once its contract's
//! `uses.packages` is locked (`locks/rust/Cargo.toml` + `Cargo.lock`), runs on its worker, and a
//! contract edited without relocking is refused again. Runs with `BLOK_POLYGLOT_E2E=1` and Cargo
//! installed; `BLOK_POLYGLOT_REQUIRE=rust` (or `all`) turns a skip into a failure.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

#[path = "support/deps.rs"]
mod support;

use blok_triggers::PolyLang;

const HANDLER: &str = r#"pub fn execute(_input: Value, _ctx: Value) -> Result<Value, NodeError> {
    let id = uuid::Uuid::from_u128(0x67e5_5044_10b1_426f_9247_bb68_0e5f_e0c8);
    Ok(json!({ "id": id.hyphenated().to_string() }))
}
"#;

#[tokio::test]
async fn a_rust_handler_uses_a_locked_crate() {
    support::prove(support::Case {
        lang: PolyLang::Rust,
        file: "greet.rs",
        source: HANDLER,
        probe: ("cargo", "--version"),
        package: ("uuid", "1", "0.8"),
        lock_files: &["Cargo.toml", "Cargo.lock"],
        input: "unused",
        expected: "67e55044-10b1-426f-9247-bb680e5fe0c8",
    })
    .await;
}
