//! ADR 0042, Swift: a handler importing `Collections` from `swift-collections` builds only once its
//! contract's `uses.packages` is locked (`locks/swift/Package.resolved`), runs on its worker, and a
//! contract edited without relocking is refused again. Runs with `BLOK_POLYGLOT_E2E=1` and Swift;
//! `BLOK_POLYGLOT_REQUIRE=swift` (or `all`) turns a skip into a failure.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

#[path = "support/deps.rs"]
mod support;

use blok_triggers::PolyLang;

const HANDLER: &str = r#"import Collections

func execute(_ input: [String: Any], _ ctx: [String: Any]) throws -> Any {
    var queue = Deque<Character>(input["name"] as? String ?? "")
    queue.prepend("@")
    return ["id": String(queue)]
}
"#;

#[tokio::test]
async fn a_swift_handler_uses_a_locked_swiftpm_package() {
    support::prove(support::Case {
        lang: PolyLang::Swift,
        file: "greet.swift",
        source: HANDLER,
        probe: ("swift", "--version"),
        package: (
            "https://github.com/apple/swift-collections",
            "1.1.4 Collections",
            "1.1.3 Collections",
        ),
        lock_files: &["Package.resolved"],
        input: "blok",
        expected: "@blok",
    })
    .await;
}
