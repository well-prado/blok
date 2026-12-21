//! ADR 0042, Ruby: a handler requiring the `mustermann` gem runs only once its contract's
//! `uses.packages` is locked (`locks/ruby/Gemfile.lock`), from a standalone bundle in
//! `.blok/build/ruby/`, and a contract edited without relocking is refused again. Runs with
//! `BLOK_POLYGLOT_E2E=1` and Bundler installed; `BLOK_POLYGLOT_REQUIRE=ruby` (or `all`) turns a
//! skip into a failure.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines
)]

#[path = "support/deps.rs"]
mod support;

use blok_triggers::PolyLang;

const HANDLER: &str = r#"require "mustermann"

def execute(input, ctx)
  { "id" => Mustermann.new("/:name.:ext").params("/#{input["name"]}")["ext"] }
end
"#;

#[tokio::test]
async fn a_ruby_handler_uses_a_locked_gem() {
    support::prove(support::Case {
        lang: PolyLang::Ruby,
        file: "greet.rb",
        source: HANDLER,
        probe: ("bundle", "--version"),
        package: ("mustermann", "~> 3.0", "~> 2.0"),
        lock_files: &["Gemfile.lock"],
        input: "blok.dev",
        expected: "dev",
    })
    .await;
}
