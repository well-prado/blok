//! End-to-end tests for `blok-ffi` proving shared TS/Python host interop, `snake_case` ⇄ `camelCase`
//! translation, WASI 0.2 co-execution, HTTP answering, and pluggable runtime readiness.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines
)]

use std::sync::Arc;

use blok_domain::{HostOs, RUNTIME_GO, RUNTIME_WASI};
use blok_engine::FakeBinaryProbe;
use blok_ffi::{ForeignKernelBuilder, map_json_keys_to_camel, map_json_keys_to_snake};
use blok_runtime_wasm::compute_sha256_digest;
use serde_json::{Value, json};

const DOUBLE_WAT: &str = r#"
(component
  (core module $guest
    (memory (export "memory") 1)
    (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32) (i32.const 1024))
    (data (i32.const 64) "{\"wasiTag\":\"sandboxed\"}")
    (func (export "execute") (param i32 i32) (result i32)
      (i32.store (i32.const 256) (i32.const 0))
      (i32.store (i32.const 260) (i32.const 64))
      (i32.store (i32.const 264) (i32.const 23))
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

#[test]
fn casing_helpers_round_trip_nested_python_and_camel_payloads() {
    let camel = json!({
        "orderId": "ord_1",
        "lineItems": [{ "unitPrice": 250, "taxRate": 0.1 }]
    });
    let snake = map_json_keys_to_snake(&camel);
    assert_eq!(
        snake,
        json!({
            "order_id": "ord_1",
            "line_items": [{ "unit_price": 250, "tax_rate": 0.1 }]
        })
    );
    assert_eq!(map_json_keys_to_camel(&snake), camel);
}

#[tokio::test]
async fn foreign_kernel_runs_python_snake_case_node_alongside_wasi_and_http_answer() {
    let mut builder = ForeignKernelBuilder::new();

    // 1. Register a Python-style foreign node (`snake_case_bridge = true`)
    let py_contract = json!({
        "id": "orders/price@1",
        "input": {
            "type": "object",
            "properties": { "orderId": { "type": "string" } },
            "required": ["orderId"]
        },
        "output": {
            "type": "object",
            "properties": { "totalCents": { "type": "integer" } },
            "required": ["totalCents"],
            "additionalProperties": false
        }
    })
    .to_string();
    builder
        .register_foreign_node(
            &py_contract,
            Arc::new(|input, _ctx| {
                Box::pin(async move {
                    // Python handler receives `order_id` in snake_case and returns `total_cents`!
                    assert_eq!(input["order_id"], "ord_99");
                    Ok(json!({ "total_cents": 4990 }))
                })
            }),
            true,
        )
        .unwrap();

    // 2. Register a sandboxed WASI 0.2 node inside the SAME foreign kernel!
    let wasm_bytes = DOUBLE_WAT.as_bytes().to_vec();
    let digest = compute_sha256_digest(&wasm_bytes);
    let wasi_contract = json!({
        "id": "wasm/tag@1",
        "input": { "type": "object", "properties": {} },
        "output": {
            "type": "object",
            "properties": { "wasiTag": { "type": "string" } },
            "required": ["wasiTag"],
            "additionalProperties": false
        }
    })
    .to_string();
    let wasi_manifest = json!({
        "version": "1",
        "artifact": {
            "uri": "memory://tag.wasm",
            "digest": digest,
            "mediaType": "application/wasm-component"
        },
        "world": { "package": "blok:runtime", "world": "blok-node", "version": "1.0.0" },
        "wasiVersion": "0.2",
        "exportName": "execute",
        "capabilityManifest": {
            "version": "1",
            "classification": "agent-compatible",
            "effects": ["read"],
            "capabilities": [],
            "secrets": [],
            "determinism": "deterministic",
            "idempotency": "idempotent",
            "maturity": "stable",
            "runtimes": ["runtime.wasi"],
            "triggers": []
        }
    })
    .to_string();
    builder
        .register_wasi_node(&wasi_contract, &wasi_manifest, wasm_bytes)
        .unwrap();

    // 3. Register HTTP workflow chaining Python foreign node -> WASI 0.2 node
    let workflow = json!({
        "name": "PriceAndTag",
        "version": "1.0.0",
        "trigger": {
            "http": { "method": "POST", "path": "/price", "status": 200 }
        },
        "steps": [
            {
                "name": "priced",
                "node": "orders/price@1",
                "inputs": { "orderId": "${request.body.orderId}" }
            },
            {
                "name": "tagged",
                "node": "wasm/tag@1",
                "inputs": {}
            }
        ],
        "result": {
            "totalCents": "${priced.totalCents}",
            "tag": "${tagged.wasiTag}"
        }
    })
    .to_string();
    builder
        .register_workflow_json("workflows/price-and-tag@1", &workflow)
        .unwrap();
    builder.enable_memory_journal();
    builder.set_binary_probe(Arc::new(FakeBinaryProbe::new(HostOs::MacOs)));
    builder
        .set_project_runtimes_json(&json!({ "enabled": { RUNTIME_WASI: {} } }).to_string())
        .unwrap();

    let kernel = builder.build().unwrap();

    // Direct call_json
    let out: Value = serde_json::from_str(
        &kernel
            .call_json(
                "workflows/price-and-tag@1",
                &json!({ "body": { "orderId": "ord_99" } }).to_string(),
                Some(&json!({ "runId": "ffi_run_1" }).to_string()),
            )
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(out, json!({ "totalCents": 4990, "tag": "sandboxed" }));

    // HTTP answer_http_json (used by thin Fastify/Hono/Express/FastAPI adapters)
    let http_ans: Value = serde_json::from_str(
        &kernel
            .answer_http_json(
                "workflows/price-and-tag@1",
                &json!({ "method": "POST", "body": { "orderId": "ord_99" } }).to_string(),
                None,
            )
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(http_ans["status"], 200);
    assert_eq!(
        http_ans["body"],
        json!({ "totalCents": 4990, "tag": "sandboxed" })
    );

    // Check runtime readiness JSON for missing Go runtime
    let rt_report: Value = serde_json::from_str(
        &kernel
            .check_project_runtimes_json(&json!({ "enabled": { RUNTIME_GO: {} } }).to_string())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(rt_report["ready"], false);
    assert_eq!(rt_report["runtimes"][0]["runtimeId"], RUNTIME_GO);
}
