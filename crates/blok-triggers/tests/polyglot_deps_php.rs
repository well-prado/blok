//! A PHP handler uses a Composer package its contract declares (ADR 0042): `composer.json`
//! generated, resolved into `locks/php/composer.lock`, installed with `--no-dev`, and a rebuild
//! with the same lock is cached. Runs with `BLOK_POLYGLOT_E2E=1` (it downloads from Packagist).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

#[path = "support/deps.rs"]
mod deps;

use blok_triggers::PolyLang;
use serde_json::json;

const HANDLER: &str = r#"<?php
use Carbon\Carbon;

return function (array $input, array $ctx) {
    return ['value' => Carbon::parse($input['date'])->addDays(3)->toDateString()];
};
"#;

#[tokio::test]
async fn a_php_handler_uses_a_locked_composer_package() {
    if !deps::ready(PolyLang::Php, &["php", "composer"]) {
        return;
    }
    let packages = json!({ "nesbot/carbon": "^3.8" });
    let (dir, handler) = deps::project(PolyLang::Php, "pkg.php", HANDLER, &packages);
    let input = json!({ "date": "2026-12-30" });

    let (out, _) = deps::call(&dir, &handler, input.clone()).await;
    assert_eq!(out["value"], "2027-01-02");
    let lock = std::fs::read_to_string(dir.join("locks/php/composer.lock")).unwrap();
    assert!(lock.contains("\"name\": \"nesbot/carbon\""), "{lock}");

    let (again, took) = deps::call(&dir, &handler, input).await;
    assert_eq!(again["value"], "2027-01-02");
    assert!(
        took.as_secs() < 3,
        "an unchanged lock must not reinstall: {took:?}"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("locks/php/composer.lock")).unwrap(),
        lock,
        "the committed lock stays as it was"
    );

    // A contract whose constraint the lock no longer satisfies relocks.
    deps::set_packages(
        &dir.join("nodes/v1/pkg"),
        &json!({ "nesbot/carbon": "^3.8", "psr/clock": "^1.0" }),
    );
    let (changed, _) = deps::call(&dir, &handler, json!({ "date": "2026-01-01" })).await;
    assert_eq!(changed["value"], "2026-01-04");
    let relocked = std::fs::read_to_string(dir.join("locks/php/composer.lock")).unwrap();
    assert_ne!(relocked, lock);
    let _ = std::fs::remove_dir_all(&dir);
}
