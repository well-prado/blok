//! ADR 0042, Go: a handler importing `github.com/google/uuid` builds only once its contract's
//! `uses.packages` is locked (`locks/go/go.mod` + `go.sum`), runs on its worker, and a contract
//! edited without relocking is refused again. Runs with `BLOK_POLYGLOT_E2E=1` and Go installed;
//! `BLOK_POLYGLOT_REQUIRE=go` (or `all`) turns a skip into a failure.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

#[path = "support/deps.rs"]
mod support;

use blok_triggers::PolyLang;

const HANDLER: &str = r#"package greet

import "github.com/google/uuid"

func Execute(input map[string]any, ctx map[string]any) (any, error) {
	id := uuid.NewSHA1(uuid.NameSpaceDNS, []byte(input["name"].(string)))
	return map[string]any{"id": id.String()}, nil
}
"#;

#[tokio::test]
async fn a_go_handler_uses_a_locked_module() {
    support::prove(support::Case {
        lang: PolyLang::Go,
        file: "greet.go",
        source: HANDLER,
        probe: ("go", "version"),
        package: ("github.com/google/uuid", "1.6.0", "1.5.0"),
        lock_files: &["go.mod", "go.sum"],
        input: "blok.dev",
        // uuid.uuid5(uuid.NAMESPACE_DNS, "blok.dev")
        expected: "66a6ba13-2336-5226-a5b4-a71221da9120",
    })
    .await;
}
