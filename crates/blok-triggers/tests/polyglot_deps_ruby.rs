//! A Ruby handler requires a gem its contract declares (ADR 0042): `Gemfile` generated, resolved
//! into `locks/ruby/Gemfile.lock`, installed standalone, and a rebuild with the same lock is cached.
//! Runs with `BLOK_POLYGLOT_E2E=1` (it downloads from rubygems.org).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

#[path = "support/deps.rs"]
mod deps;

use blok_triggers::PolyLang;
use serde_json::json;

const HANDLER: &str = r#"require "mustermann"

def execute(input, ctx)
  { "value" => Mustermann.new("/books/:id").params(input["path"])["id"] }
end
"#;

#[tokio::test]
async fn a_ruby_handler_uses_a_locked_gem() {
    if !deps::ready(PolyLang::Ruby, &["ruby", "bundle"]) {
        return;
    }
    let packages = json!({ "mustermann": "~> 3.0" });
    let (dir, handler) = deps::project(PolyLang::Ruby, "pkg.rb", HANDLER, &packages);
    let input = json!({ "path": "/books/42" });

    let (out, _) = deps::call(&dir, &handler, input.clone()).await;
    assert_eq!(out["value"], "42");
    let lock = std::fs::read_to_string(dir.join("locks/ruby/Gemfile.lock")).unwrap();
    assert!(lock.contains("mustermann (~> 3.0)"), "{lock}");

    let (again, took) = deps::call(&dir, &handler, input).await;
    assert_eq!(again["value"], "42");
    assert!(
        took.as_secs() < 3,
        "an unchanged lock must not reinstall: {took:?}"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("locks/ruby/Gemfile.lock")).unwrap(),
        lock,
        "the committed lock stays as it was"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
