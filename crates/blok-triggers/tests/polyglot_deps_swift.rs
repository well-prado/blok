//! A Swift handler importing a `SwiftPM` package (`swift-collections`) through the generated
//! `Package.swift`, locked in `locks/swift/Package.resolved` (ADR 0042). Runs with
//! `BLOK_POLYGLOT_E2E=1` and Swift; clones from GitHub the first time.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

#[path = "support/deps_e2e.rs"]
mod support;

use blok_triggers::PolyLang;
use serde_json::json;

const HANDLER: &str = r#"import Collections

func execute(_ input: [String: Any], _ ctx: [String: Any]) throws -> Any {
    var queue = Deque<Int>([2, 3])
    queue.prepend(1)
    return ["queue": Array(queue)]
}
"#;

#[tokio::test]
async fn a_swift_handler_uses_a_locked_swiftpm_package() {
    support::run(support::Case {
        lang: PolyLang::Swift,
        file: "demo.swift",
        source: HANDLER,
        package: (
            "https://github.com/apple/swift-collections",
            "1.1.4 Collections",
        ),
        other_version: "1.1.3 Collections",
        lock: "Package.resolved",
        probe: ("swift", "--version"),
        expect: json!({ "queue": [1, 2, 3] }),
    })
    .await;
}
