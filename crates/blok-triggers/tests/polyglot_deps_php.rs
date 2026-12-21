//! ADR 0042, PHP: a handler using `nesbot/carbon` runs only once its contract's `uses.packages` is
//! locked (`locks/php/composer.lock`), from `vendor/` in `.blok/build/php/`, and a contract edited
//! without relocking is refused again. Runs with `BLOK_POLYGLOT_E2E=1` and Composer installed;
//! `BLOK_POLYGLOT_REQUIRE=php` (or `all`) turns a skip into a failure.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines
)]

#[path = "support/deps.rs"]
mod support;

use blok_triggers::PolyLang;

const HANDLER: &str = r"<?php
use Carbon\Carbon;

return function (array $input, array $ctx) {
    return ['id' => Carbon::parse($input['name'])->addDays(3)->toDateString()];
};
";

#[tokio::test]
async fn a_php_handler_uses_a_locked_composer_package() {
    support::prove(support::Case {
        lang: PolyLang::Php,
        file: "greet.php",
        source: HANDLER,
        probe: ("composer", "--version"),
        package: ("nesbot/carbon", "^3.8", "^3.0"),
        lock_files: &["composer.lock"],
        input: "2026-12-30",
        expected: "2027-01-02",
    })
    .await;
}
