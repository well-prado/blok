//! ADR 0042, Dart: a handler importing the pub package `collection` builds only once its
//! contract's `uses.packages` is locked (`locks/dart/pubspec.lock`), runs on its worker, and a
//! contract edited without relocking is refused again. Runs with `BLOK_POLYGLOT_E2E=1` and the Dart
//! SDK; `BLOK_POLYGLOT_REQUIRE=dart` (or `all`) turns a skip into a failure.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

#[path = "support/deps.rs"]
mod support;

use blok_triggers::PolyLang;

const HANDLER: &str = r"import 'package:collection/collection.dart';

Future<Map<String, Object?>> execute(Map<String, dynamic> input, Map<String, dynamic> ctx) async {
  final letters = (input['name'] as String).split('').sorted((a, b) => a.compareTo(b));
  return {'id': letters.join()};
}
";

#[tokio::test]
async fn a_dart_handler_uses_a_locked_pub_package() {
    support::prove(support::Case {
        lang: PolyLang::Dart,
        file: "greet.dart",
        source: HANDLER,
        probe: ("dart", "--version"),
        package: ("collection", "^1.19.0", "^1.18.0"),
        lock_files: &["pubspec.lock"],
        input: "blok",
        expected: "bklo",
    })
    .await;
}
