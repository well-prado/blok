//! Real Wasmtime WASI 0.2 Component Model sandbox integration tests.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines
)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use blok_domain::{
    CapabilityClassification, CapabilityDeterminism, CapabilityEffect, CapabilityIdempotency,
    CapabilityManifestV1, CapabilityMaturity, JsonSchema, NodeContract, OrderedInputs,
    Sha256Digest, Step, WasiComponentArtifact, WasiComponentLimits, WasiComponentManifestV1,
    WasiComponentWorld, Workflow,
};
use blok_engine::{EngineBuilder, Logger};
use blok_runtime_wasm::{WasiNodeHandler, WasmHost, WasmHostConfig, compute_sha256_digest};
use serde_json::json;

/// Real WASI 0.2 Component returning `ok("{\"status\":\"ok\",\"runtime\":\"wasi\"}")` and calling `host::log`.
const OK_COMPONENT_WAT: &str = r#"
(component
  (import "blok:runtime/host@1.0.0"
    (instance $host
      (export "log" (func (param "level" string) (param "message" string)))
    )
  )
  (alias export $host "log" (func $host_log))

  (core module $mem_mod
    (memory (export "memory") 1)
    (global $bump (mut i32) (i32.const 1024))
    (func (export "cabi_realloc") (param $old_ptr i32) (param $old_size i32) (param $align i32) (param $new_size i32) (result i32)
      (local $ptr i32)
      (local.set $ptr (global.get $bump))
      (global.set $bump (i32.add (global.get $bump) (local.get $new_size)))
      (local.get $ptr)
    )
  )
  (core instance $mem_inst (instantiate $mem_mod))
  (alias core export $mem_inst "memory" (core memory $memory))
  (alias core export $mem_inst "cabi_realloc" (core func $realloc))

  (core func $core_log (canon lower (func $host_log) (memory $memory) string-encoding=utf8))

  (core module $guest
    (import "env" "memory" (memory 1))
    (import "env" "log" (func $log (param i32 i32 i32 i32)))
    (data (i32.const 16) "info")
    (data (i32.const 32) "hello from wasi sandbox")
    (data (i32.const 64) "{\"status\":\"ok\",\"runtime\":\"wasi\"}")
    ;; Retptr area at offset 256: [discriminant=0 (ok), ptr=64, len=32]
    (func (export "execute") (param $in_ptr i32) (param $in_len i32) (result i32)
      (call $log (i32.const 16) (i32.const 4) (i32.const 32) (i32.const 23))
      (i32.store (i32.const 256) (i32.const 0))
      (i32.store (i32.const 260) (i32.const 64))
      (i32.store (i32.const 264) (i32.const 32))
      (i32.const 256)
    )
  )
  (core instance $guest_inst (instantiate $guest
    (with "env" (instance
      (export "memory" (memory $memory))
      (export "log" (func $core_log))
    ))
  ))

  (func (export "execute") (param "input-json" string) (result (result string (error string)))
    (canon lift
      (core func $guest_inst "execute")
      (memory $memory)
      (realloc $realloc)
      string-encoding=utf8
    )
  )
)
"#;

/// Real WASI 0.2 Component with an infinite loop to verify deterministic fuel exhaustion.
const SPIN_COMPONENT_WAT: &str = r#"
(component
  (core module $guest
    (memory (export "memory") 1)
    (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32) (i32.const 1024))
    (func (export "execute") (param i32 i32) (result i32)
      (loop $spin (br $spin))
      (i32.const 0)
    )
  )
  (core instance $guest_inst (instantiate $guest))
  (alias core export $guest_inst "memory" (core memory $memory))
  (alias core export $guest_inst "cabi_realloc" (core func $realloc))
  (func (export "execute") (param "input-json" string) (result (result string (error string)))
    (canon lift
      (core func $guest_inst "execute")
      (memory $memory)
      (realloc $realloc)
      string-encoding=utf8
    )
  )
)
"#;

/// Real WASI 0.2 Component returning structured error `err("{\"code\":\"card_declined\",\"message\":\"declined by wasi\"}")`.
const ERR_COMPONENT_WAT: &str = r#"
(component
  (core module $guest
    (memory (export "memory") 1)
    (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32) (i32.const 1024))
    (data (i32.const 64) "{\"code\":\"card_declined\",\"message\":\"declined by wasi\"}")
    ;; Retptr at 256: [discriminant=1 (err), ptr=64, len=53]
    (func (export "execute") (param i32 i32) (result i32)
      (i32.store (i32.const 256) (i32.const 1))
      (i32.store (i32.const 260) (i32.const 64))
      (i32.store (i32.const 264) (i32.const 53))
      (i32.const 256)
    )
  )
  (core instance $guest_inst (instantiate $guest))
  (alias core export $guest_inst "memory" (core memory $memory))
  (alias core export $guest_inst "cabi_realloc" (core func $realloc))
  (func (export "execute") (param "input-json" string) (result (result string (error string)))
    (canon lift
      (core func $guest_inst "execute")
      (memory $memory)
      (realloc $realloc)
      string-encoding=utf8
    )
  )
)
"#;

#[derive(Default)]
struct CaptureLog {
    infos: Mutex<Vec<String>>,
}

impl Logger for CaptureLog {
    fn info(&self, message: &str) {
        self.infos.lock().unwrap().push(message.to_owned());
    }
    fn error(&self, _message: &str) {}
}

fn manifest_for(
    bytes: &[u8],
    capabilities: Vec<String>,
    fuel: Option<u64>,
) -> WasiComponentManifestV1 {
    WasiComponentManifestV1 {
        version: "1".to_owned(),
        artifact: WasiComponentArtifact {
            uri: "memory://test.wasm".to_owned(),
            digest: Sha256Digest::parse(compute_sha256_digest(bytes)).unwrap(),
            media_type: "application/wasm-component".to_owned(),
            size_bytes: Some(bytes.len() as u64),
        },
        world: WasiComponentWorld {
            package: "blok:runtime".to_owned(),
            world: "blok-node".to_owned(),
            version: "1.0.0".to_owned(),
        },
        wasi_version: "0.2".to_owned(),
        export_name: "execute".to_owned(),
        capability_manifest: CapabilityManifestV1 {
            version: "1".to_owned(),
            classification: CapabilityClassification::AgentCompatible,
            effects: vec![CapabilityEffect::Read],
            capabilities,
            secrets: vec![],
            determinism: CapabilityDeterminism::Deterministic,
            idempotency: CapabilityIdempotency::Idempotent,
            maturity: CapabilityMaturity::Stable,
            resources: None,
            runtimes: vec!["runtime.wasi".to_owned()],
            triggers: vec![],
        },
        limits: Some(WasiComponentLimits {
            fuel,
            max_duration_ms: Some(2_000),
            max_memory_bytes: Some(8 * 1024 * 1024),
            ..WasiComponentLimits::default()
        }),
    }
}

fn ok_contract(id: &str) -> NodeContract {
    let mut out = BTreeMap::new();
    out.insert("status".to_owned(), JsonSchema::kind("string"));
    out.insert("runtime".to_owned(), JsonSchema::kind("string"));
    NodeContract::new(
        id,
        JsonSchema::object(BTreeMap::new(), vec![]),
        JsonSchema::object(out, vec!["status".to_owned(), "runtime".to_owned()]).closed(),
    )
}

#[tokio::test]
async fn wasi_component_executes_logs_caches_and_runs_inside_engine() {
    let bytes = OK_COMPONENT_WAT.as_bytes().to_vec();
    let host = Arc::new(WasmHost::new(WasmHostConfig::default()).unwrap());
    let logger = Arc::new(CaptureLog::default());

    let handler = Arc::new(WasiNodeHandler::new(
        ok_contract("wasm/ok@1"),
        manifest_for(&bytes, vec![], Some(1_000_000)),
        bytes,
        Arc::clone(&host),
    ));

    let wf = Workflow {
        input: None,
        schema: None,
        name: "WasiDemo".to_owned(),
        description: None,
        version: Some("1.0.0".to_owned()),
        trigger: None,
        steps: vec![blok_domain::Entry::Step(Step {
            name: "run".to_owned(),
            node: "wasm/ok@1".to_owned(),
            inputs: OrderedInputs::new(),
            connect: BTreeMap::new(),
            sealed: BTreeMap::new(),
            stream: None,
            condition: None,
            each: None,
            concurrency: None,
            until: None,
            retries: None,
            deadline: None,
            off: false,
            never_store: false,
            on_error: None,
            catch: None,
            undo: None,
            output: None,
        })],
        result: None,
        response: None,
        tags: std::collections::BTreeMap::new(),
        timeout: None,
        never_store: false,
        continuous: false,
    };

    let (engine, _) = EngineBuilder::new()
        .node(handler)
        .workflow("workflows/wasi-demo@1", wf)
        .logger(Arc::clone(&logger) as Arc<dyn Logger>)
        .build()
        .unwrap();

    let out = engine
        .call("workflows/wasi-demo@1", json!({}))
        .await
        .unwrap();
    assert_eq!(out, json!({ "status": "ok", "runtime": "wasi" }));
    assert_eq!(host.stats().cached_components, 1);
    assert_eq!(
        *logger.infos.lock().unwrap(),
        vec!["hello from wasi sandbox".to_owned()]
    );
}

#[tokio::test]
async fn wasi_component_aborts_on_fuel_exhaustion() {
    let bytes = SPIN_COMPONENT_WAT.as_bytes().to_vec();
    let host = Arc::new(WasmHost::new(WasmHostConfig::default()).unwrap());
    let handler = Arc::new(WasiNodeHandler::new(
        ok_contract("wasm/spin@1"),
        manifest_for(&bytes, vec![], Some(5_000)),
        bytes,
        host,
    ));

    let (engine, _) = EngineBuilder::new().node(handler).build().unwrap();
    let err = engine.call("wasm/spin@1", json!({})).await.unwrap_err();
    assert_eq!(err.code, "wasi_out_of_fuel");
    assert_eq!(err.node, "wasm/spin@1");
}

#[tokio::test]
async fn wasi_component_enforces_digest_integrity_and_capability_allowlist() {
    let bytes = OK_COMPONENT_WAT.as_bytes().to_vec();
    let host = Arc::new(WasmHost::new(WasmHostConfig::default()).unwrap());

    // 1. Tampered bytes fail closed before compilation
    let mut bad_manifest = manifest_for(&bytes, vec![], Some(100_000));
    bad_manifest.artifact.digest = Sha256Digest::parse(
        "sha256:0000000000000000000000000000000000000000000000000000000000000000",
    )
    .unwrap();
    let tampered = Arc::new(WasiNodeHandler::new(
        ok_contract("wasm/tampered@1"),
        bad_manifest,
        bytes.clone(),
        Arc::clone(&host),
    ));
    let (engine_tampered, _) = EngineBuilder::new().node(tampered).build().unwrap();
    let err = engine_tampered
        .call("wasm/tampered@1", json!({}))
        .await
        .unwrap_err();
    assert_eq!(err.code, "wasi_digest_mismatch");

    // 2. Unapproved capability fails closed before compilation
    let cap_manifest = manifest_for(&bytes, vec!["network.http".to_owned()], Some(100_000));
    let unapproved = Arc::new(WasiNodeHandler::new(
        ok_contract("wasm/net@1"),
        cap_manifest.clone(),
        bytes.clone(),
        Arc::clone(&host),
    ));
    let (engine_denied, _) = EngineBuilder::new().node(unapproved).build().unwrap();
    let err = engine_denied
        .call("wasm/net@1", json!({}))
        .await
        .unwrap_err();
    assert_eq!(err.code, "wasi_capability_denied");

    // 3. Approving the capability allows execution
    let host_allowed = Arc::new(
        WasmHost::new(WasmHostConfig {
            approved_capabilities: BTreeSet::from(["network.http".to_owned()]),
            ..WasmHostConfig::default()
        })
        .unwrap(),
    );
    let approved = Arc::new(WasiNodeHandler::new(
        ok_contract("wasm/net@1"),
        cap_manifest,
        bytes,
        host_allowed,
    ));
    let (engine_ok, _) = EngineBuilder::new().node(approved).build().unwrap();
    let out = engine_ok.call("wasm/net@1", json!({})).await.unwrap();
    assert_eq!(out["runtime"], "wasi");
}

#[tokio::test]
async fn wasi_component_propagates_declared_business_error_and_blocks_undeclared() {
    let bytes = ERR_COMPONENT_WAT.as_bytes().to_vec();
    let host = Arc::new(WasmHost::new(WasmHostConfig::default()).unwrap());

    // Declared error -> preserved as business error
    let mut declared_contract = ok_contract("wasm/pay@1");
    declared_contract.errors = vec!["card_declined".to_owned()];
    let declared = Arc::new(WasiNodeHandler::new(
        declared_contract,
        manifest_for(&bytes, vec![], Some(100_000)),
        bytes.clone(),
        Arc::clone(&host),
    ));
    let (engine, _) = EngineBuilder::new().node(declared).build().unwrap();
    let err = engine.call("wasm/pay@1", json!({})).await.unwrap_err();
    assert_eq!(err.code, "card_declined");
    assert_eq!(err.message, "declined by wasi");

    // Undeclared error -> converted to `unexpected` bug error (PATTERN.md step 3)
    let undeclared = Arc::new(WasiNodeHandler::new(
        ok_contract("wasm/pay-undeclared@1"),
        manifest_for(&bytes, vec![], Some(100_000)),
        bytes,
        host,
    ));
    let (engine2, _) = EngineBuilder::new().node(undeclared).build().unwrap();
    let err2 = engine2
        .call("wasm/pay-undeclared@1", json!({}))
        .await
        .unwrap_err();
    assert_eq!(err2.code, "unexpected");
}

/// The digest is checked when the component is compiled, not on every call: a second call with
/// bytes that would fail the check runs the component already verified, and nothing unverified.
#[tokio::test]
async fn a_verified_component_is_not_hashed_again_on_each_call() {
    let bytes = OK_COMPONENT_WAT.as_bytes().to_vec();
    let host = Arc::new(WasmHost::new(WasmHostConfig::default()).unwrap());
    let manifest = manifest_for(&bytes, vec![], Some(100_000));
    let run = |bytes: Vec<u8>| {
        let handler = Arc::new(WasiNodeHandler::new(
            ok_contract("wasm/ok@1"),
            manifest.clone(),
            bytes,
            Arc::clone(&host),
        ));
        EngineBuilder::new().node(handler).build().unwrap().0
    };
    let first = run(bytes.clone())
        .call("wasm/ok@1", json!({}))
        .await
        .unwrap();
    let mut other = bytes;
    other.extend_from_slice(b" ");
    let again = run(other).call("wasm/ok@1", json!({})).await.unwrap();
    assert_eq!(first, again);
    assert_eq!(host.stats().cached_components, 1);
}
