//! `blokctl prove` (ADR 0043): a node's Lean proof is checked in a fresh folder, a hole, an extra
//! axiom, a forbidden command or an unreviewed spec change is refused, the receipt goes to
//! blok.lock, and `blokctl check` warns once the node changes after it. Runs when `lean` (or
//! `$BLOK_LEAN`) is installed; `BLOK_PROVE_REQUIRE=1` (CI) fails it when Lean is missing.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};

use blok_cli::{Cli, execute_cli};
use blok_domain::HostOs;
use blok_engine::FakeBinaryProbe;
use clap::Parser;

fn fresh_dir(label: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("blok-prove-e2e-{label}-{nanos}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn cli(dir: &Path, args: &[&str]) -> Result<String, blok_domain::BlokError> {
    let mut full = vec!["blokctl"];
    full.extend_from_slice(args);
    execute_cli(
        Cli::parse_from(full),
        dir,
        &FakeBinaryProbe::new(HostOs::Linux),
    )
    .await
}

fn lean_installed() -> bool {
    let lean = std::env::var("BLOK_LEAN").unwrap_or_else(|_| "lean".to_owned());
    std::process::Command::new(lean)
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

const CONTRACT: &str = r#"{
  "id": "pay/split@1",
  "input": {
    "type": "object",
    "required": ["grossCents", "feeCents"],
    "properties": {
      "grossCents": { "type": "integer", "minimum": 0, "maximum": 100000000 },
      "feeCents": { "type": "integer", "minimum": 0, "maximum": 100000000 }
    }
  },
  "output": {
    "type": "object", "required": ["merchant", "platform"], "additionalProperties": false,
    "properties": { "merchant": { "type": "integer" }, "platform": { "type": "integer" } }
  },
  "errors": ["fee_above_gross"],
  "effects": [],
  "properties": [
    { "name": "adds up", "holds": "output.merchant + output.platform == input.grossCents" }
  ],
  "proof": { "prover": "lean", "spec": "proofs/Split.lean", "theorems": ["Split.adds_up"] }
}"#;

const HANDLER: &str = r#"export default async function execute(input: { grossCents: number; feeCents: number }) {
  if (input.feeCents > input.grossCents) {
    const err = new Error("fee above gross") as Error & { code: string };
    err.code = "fee_above_gross";
    throw err;
  }
  return { merchant: input.grossCents - input.feeCents, platform: input.feeCents };
}
"#;

const SPEC: &str = "namespace Split\n\
def merchant (g fee : Nat) : Nat := g - fee\n\
theorem adds_up (g fee : Nat) (h : fee ≤ g) : merchant g fee + fee = g := by\n  unfold merchant; omega\n\
end Split\n";

fn write(dir: &Path, rel: &str, text: &str) {
    let path = dir.join("nodes/v1/split").join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

async fn refused(dir: &Path, args: &[&str], why: &str) {
    let err = cli(dir, args).await.unwrap_err();
    assert_eq!(err.code, "node_proof_failed", "{err}");
    assert!(err.message.contains(why), "{err}");
}

#[tokio::test]
async fn a_proved_node_gets_a_receipt_and_cheats_are_refused() {
    if !lean_installed() {
        assert!(
            std::env::var("BLOK_PROVE_REQUIRE").is_err(),
            "BLOK_PROVE_REQUIRE is set and Lean is not installed"
        );
        return;
    }
    let root = fresh_dir("journey");
    cli(&root, &["init", "pay", "--runtimes", "runtime.nodejs"])
        .await
        .unwrap();
    let dir = root.join("pay");
    write(&dir, "split.contract.json", CONTRACT);
    write(&dir, "split.ts", HANDLER);
    write(&dir, "proofs/Split.lean", SPEC);

    let out = cli(&dir, &["prove"]).await.unwrap();
    assert!(
        out.contains("ok   pay/split@1: 1 theorem(s) accepted"),
        "{out}"
    );
    let lock = std::fs::read_to_string(dir.join("blok.lock")).unwrap();
    assert!(lock.contains("\"Split.adds_up\""), "{lock}");
    let checked = cli(&dir, &["check"]).await.unwrap();
    assert!(!checked.contains("Prove:"), "{checked}");

    // A weaker claim is refused until someone accepts the change on purpose, and a hole,
    // an axiom of its own or a command that prints at check time are refused even then.
    write(
        &dir,
        "proofs/Split.lean",
        &SPEC.replace("(h : fee ≤ g) ", "(h : fee ≤ g) (h2 : 0 < g) "),
    );
    refused(&dir, &["prove"], "changed since the receipt").await;
    write(
        &dir,
        "proofs/Split.lean",
        &SPEC.replace("unfold merchant; omega", "sorry"),
    );
    refused(&dir, &["prove", "--update"], "has a hole").await;
    let axiom = SPEC
        .replace("theorem adds_up", "axiom trust_me : False\ntheorem adds_up")
        .replace("unfold merchant; omega", "exact trust_me.elim");
    write(&dir, "proofs/Split.lean", &axiom);
    refused(
        &dir,
        &["prove", "--update"],
        "rests on the axiom Split.trust_me",
    )
    .await;
    write(&dir, "proofs/Split.lean", &format!("{SPEC}#eval 1\n"));
    refused(&dir, &["prove", "--update"], "may not hold `#eval`").await;

    // The node changes after its proof: `check` says so.
    write(&dir, "proofs/Split.lean", SPEC);
    write(&dir, "split.ts", &format!("{HANDLER}// changed\n"));
    let stale = cli(&dir, &["check"]).await.unwrap();
    assert!(
        stale.contains("pay/split@1: the node changed after its proof"),
        "{stale}"
    );
}

#[tokio::test]
async fn a_proof_with_no_properties_is_refused_when_the_project_loads() {
    let root = fresh_dir("noprops");
    cli(&root, &["init", "pay", "--runtimes", "runtime.nodejs"])
        .await
        .unwrap();
    let dir = root.join("pay");
    let contract = CONTRACT.replace(
        r#""properties": [
    { "name": "adds up", "holds": "output.merchant + output.platform == input.grossCents" }
  ],"#,
        "",
    );
    write(&dir, "split.contract.json", &contract);
    write(&dir, "split.ts", HANDLER);
    let err = cli(&dir, &["check"]).await.unwrap_err();
    assert!(err.message.contains("a proved node also declares"), "{err}");
}
