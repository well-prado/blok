//! A Dart handler importing a pub package (`collection`) through the generated `pubspec.yaml`,
//! locked in `locks/dart/pubspec.lock` (ADR 0042). Runs with `BLOK_POLYGLOT_E2E=1` and the Dart
//! SDK; reaches pub.dev the first time.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

#[path = "support/deps_e2e.rs"]
mod support;

use blok_triggers::PolyLang;
use serde_json::json;

const HANDLER: &str = r"import 'package:collection/collection.dart';

Future<Map<String, Object?>> execute(Map<String, dynamic> input, Map<String, dynamic> ctx) async {
  return {'sorted': [3, 1, 2].sorted((a, b) => a - b), 'max': [3, 1, 2].max};
}
";

#[tokio::test]
async fn a_dart_handler_uses_a_locked_pub_package() {
    support::run(support::Case {
        lang: PolyLang::Dart,
        file: "demo.dart",
        source: HANDLER,
        package: ("collection", "^1.19.0"),
        other_version: "1.18.0",
        lock: "pubspec.lock",
        probe: ("dart", "--version"),
        expect: json!({ "sorted": [1, 2, 3], "max": 3 }),
    })
    .await;
}
