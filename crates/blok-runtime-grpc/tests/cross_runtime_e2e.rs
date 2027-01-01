//! End-to-end cross-runtime test: ONE workflow running a Native Rust node,
//! a sandboxed WASI 0.2 Component node, AND a remote Tonic gRPC sidecar node
//! (with `ListNodes` discovery, `Health`, `ExecuteStream`, and ADR 0014 `blob-v1` Claim-Check).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines
)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use blok_domain::{
    BlokError, CapabilityClassification, CapabilityDeterminism, CapabilityIdempotency,
    CapabilityManifestV1, CapabilityMaturity, Entry, JsonSchema, NodeContract, OrderedInputs,
    Sha256Digest, Step, WasiComponentArtifact, WasiComponentManifestV1, WasiComponentWorld,
    Workflow,
};
use blok_engine::{CallOptions, EngineBuilder, NodeContext, NodeHandler};
use blok_proto::v1::node_runtime_server::{NodeRuntime, NodeRuntimeServer};
use blok_proto::v1::{
    ExecuteEvent, ExecuteRequest, ExecuteResponse, HealthRequest, HealthResponse, ListNodesRequest,
    ListNodesResponse, NodeStarted, PartialResult, Progress, execute_event, health_response,
};
use blok_proto::{blok_error_to_proto, descriptor_from_contract};
use blok_runtime_grpc::{
    BLOB_V1_CAPABILITY, BlobConfig, BlobOffloader, GrpcClientConfig, GrpcRuntimeClient, StreamFrame,
};
use blok_runtime_wasm::{WasiNodeHandler, WasmHost, WasmHostConfig, compute_sha256_digest};
use futures::{Stream, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite, DuplexStream, ReadBuf};
use tonic::transport::server::Connected;
use tonic::transport::{Endpoint, Server, Uri};
use tonic::{Request, Response, Status};
use tower::service_fn;

const WASI_ENRICH_WAT: &str = r#"
(component
  (core module $guest
    (memory (export "memory") 1)
    (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32) (i32.const 1024))
    (data (i32.const 64) "{\"tier\":\"gold\",\"bonus\":25}")
    (func (export "execute") (param i32 i32) (result i32)
      (i32.store (i32.const 256) (i32.const 0))
      (i32.store (i32.const 260) (i32.const 64))
      (i32.store (i32.const 264) (i32.const 26))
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

/// Mock language SDK gRPC server (mimics Python/Go sidecar implementing `blok.runtime.v1.NodeRuntime`).
struct MockSidecarServer {
    blob_dir: PathBuf,
    saw_blob_sentinel: Arc<AtomicBool>,
    score_contract: NodeContract,
}

#[tonic::async_trait]
impl NodeRuntime for MockSidecarServer {
    type ExecuteStreamStream =
        Pin<Box<dyn Stream<Item = Result<ExecuteEvent, Status>> + Send + 'static>>;

    async fn execute(
        &self,
        request: Request<ExecuteRequest>,
    ) -> Result<Response<ExecuteResponse>, Status> {
        let req = request.into_inner();
        let node_name = req.node.as_ref().map_or("", |n| n.name.as_str());
        if BlobOffloader::is_sentinel(&req.inputs) {
            self.saw_blob_sentinel.store(true, Ordering::SeqCst);
        }
        let raw = BlobOffloader::resolve_if_sentinel(&self.blob_dir, &req.inputs)
            .map_err(Status::internal)?;
        let input: Value =
            serde_json::from_slice(&raw).map_err(|e| Status::invalid_argument(e.to_string()))?;

        if input.get("forceError").and_then(Value::as_bool) == Some(true) {
            let err = BlokError::business("score_rejected", "Risk threshold exceeded", node_name);
            return Ok(Response::new(ExecuteResponse {
                success: false,
                data: Vec::new(),
                content_type: "application/json".to_owned(),
                error: Some(blok_error_to_proto(&err, "runtime.python3")),
                vars_delta: Vec::new(),
                logs: Vec::new(),
                metrics: None,
            }));
        }

        let base = input["base"].as_i64().unwrap_or(0);
        let bonus = input["bonus"].as_i64().unwrap_or(0);
        let payload_len = input["blobText"].as_str().map_or(0, str::len);
        let out = json!({
            "finalScore": base + bonus,
            "receivedBytes": payload_len,
            "runtime": "grpc-python3"
        });
        Ok(Response::new(ExecuteResponse {
            success: true,
            data: serde_json::to_vec(&out).unwrap(),
            content_type: "application/json".to_owned(),
            error: None,
            vars_delta: Vec::new(),
            logs: Vec::new(),
            metrics: None,
        }))
    }

    async fn execute_stream(
        &self,
        _request: Request<ExecuteRequest>,
    ) -> Result<Response<Self::ExecuteStreamStream>, Status> {
        let events = vec![
            Ok(ExecuteEvent {
                event: Some(execute_event::Event::Started(NodeStarted { at: None })),
            }),
            Ok(ExecuteEvent {
                event: Some(execute_event::Event::Progress(Progress {
                    percent: 50.0,
                    phase: "scoring".to_owned(),
                })),
            }),
            Ok(ExecuteEvent {
                event: Some(execute_event::Event::Partial(PartialResult {
                    snapshot_json: serde_json::to_vec(&json!({ "chunk": "halfway" })).unwrap(),
                })),
            }),
            Ok(ExecuteEvent {
                event: Some(execute_event::Event::Final(ExecuteResponse {
                    success: true,
                    data: serde_json::to_vec(&json!({ "done": true })).unwrap(),
                    content_type: "application/json".to_owned(),
                    error: None,
                    vars_delta: Vec::new(),
                    logs: Vec::new(),
                    metrics: None,
                })),
            }),
        ];
        Ok(Response::new(Box::pin(futures::stream::iter(events))))
    }

    async fn health(
        &self,
        _request: Request<HealthRequest>,
    ) -> Result<Response<HealthResponse>, Status> {
        Ok(Response::new(HealthResponse {
            status: i32::from(health_response::Status::Serving),
            sdk_version: "3.0.0-alpha.0".to_owned(),
            registered_nodes: vec![self.score_contract.id.clone()],
        }))
    }

    async fn list_nodes(
        &self,
        _request: Request<ListNodesRequest>,
    ) -> Result<Response<ListNodesResponse>, Status> {
        Ok(Response::new(ListNodesResponse {
            nodes: vec![descriptor_from_contract(&self.score_contract)],
            sdk_name: "blok-python3".to_owned(),
            sdk_version: "3.0.0-alpha.0".to_owned(),
            proto_version: "1.0.0".to_owned(),
            capabilities: vec![BLOB_V1_CAPABILITY.to_owned()],
        }))
    }
}

struct NativePrepareNode(NodeContract);

#[async_trait]
impl NodeHandler for NativePrepareNode {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        let amount = input["amount"].as_i64().unwrap();
        Ok(json!({
            "base": amount * 2,
            "blobText": "x".repeat(512)
        }))
    }
}

fn score_contract() -> NodeContract {
    let mut in_props = BTreeMap::new();
    in_props.insert("base".to_owned(), JsonSchema::kind("integer"));
    in_props.insert("bonus".to_owned(), JsonSchema::kind("integer"));
    in_props.insert("blobText".to_owned(), JsonSchema::kind("string"));
    let mut out_props = BTreeMap::new();
    out_props.insert("finalScore".to_owned(), JsonSchema::kind("integer"));
    out_props.insert("receivedBytes".to_owned(), JsonSchema::kind("integer"));
    out_props.insert("runtime".to_owned(), JsonSchema::kind("string"));
    NodeContract::new(
        "py/score@1",
        JsonSchema::object(
            in_props,
            vec!["base".to_owned(), "bonus".to_owned(), "blobText".to_owned()],
        ),
        JsonSchema::object(
            out_props,
            vec![
                "finalScore".to_owned(),
                "receivedBytes".to_owned(),
                "runtime".to_owned(),
            ],
        )
        .closed(),
    )
}

struct DuplexIo(DuplexStream);

impl Connected for DuplexIo {
    type ConnectInfo = ();
    fn connect_info(&self) -> Self::ConnectInfo {}
}

impl AsyncRead for DuplexIo {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl AsyncWrite for DuplexIo {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

#[tokio::test]
async fn unified_workflow_chains_native_rust_wasi_sandbox_and_grpc_with_blob_claim_check() {
    let blob_dir = std::env::temp_dir().join(format!("blok-blob-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&blob_dir);
    std::fs::create_dir_all(&blob_dir).unwrap();

    let saw_blob = Arc::new(AtomicBool::new(false));
    let server = MockSidecarServer {
        blob_dir: blob_dir.clone(),
        saw_blob_sentinel: Arc::clone(&saw_blob),
        score_contract: score_contract(),
    };

    // Real Tonic HTTP/2 + gRPC server over an in-memory duplex transport (sandbox-safe, zero TCP ports)
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let incoming =
        futures::stream::once(async move { Ok::<_, std::io::Error>(DuplexIo(server_io)) });
    let server_task = tokio::spawn(async move {
        Server::builder()
            .add_service(NodeRuntimeServer::new(server))
            .serve_with_incoming(incoming)
            .await
            .unwrap();
    });

    let mut client_io_slot = Some(client_io);
    let channel = Endpoint::try_from("http://[::]:50051")
        .unwrap()
        .connect_with_connector(service_fn(move |_: Uri| {
            let io = client_io_slot.take();
            async move {
                io.map(hyper_util::rt::TokioIo::new)
                    .ok_or_else(|| std::io::Error::other("duplex stream already taken"))
            }
        }))
        .await
        .unwrap();

    // 1. Construct GrpcRuntimeClient over the live HTTP/2 channel and discover nodes via `ListNodes`
    let mut grpc_cfg = GrpcClientConfig::new("runtime.python3", "http://[::]:50051");
    grpc_cfg.blob = Some(BlobConfig {
        dir: blob_dir.clone(),
        threshold_bytes: 128, // Force blob-v1 offload on the 512-byte payload
    });
    let grpc_client = GrpcRuntimeClient::from_channel(grpc_cfg, channel);

    let health = grpc_client.health().await.unwrap();
    assert!(health.serving);
    assert_eq!(health.registered_nodes, vec!["py/score@1"]);

    let grpc_handlers = grpc_client.discover_handlers().await.unwrap();
    assert_eq!(grpc_handlers.len(), 1);

    // 2. Build Native Rust node
    let mut prep_in = BTreeMap::new();
    prep_in.insert("amount".to_owned(), JsonSchema::kind("integer"));
    let mut prep_out = BTreeMap::new();
    prep_out.insert("base".to_owned(), JsonSchema::kind("integer"));
    prep_out.insert("blobText".to_owned(), JsonSchema::kind("string"));
    let native_node = Arc::new(NativePrepareNode(NodeContract::new(
        "local/prepare@1",
        JsonSchema::object(prep_in, vec!["amount".to_owned()]),
        JsonSchema::object(prep_out, vec!["base".to_owned(), "blobText".to_owned()]).closed(),
    )));

    // 3. Build WASI 0.2 Component node
    let wasi_bytes = WASI_ENRICH_WAT.as_bytes().to_vec();
    let wasm_host = Arc::new(WasmHost::new(WasmHostConfig::default()).unwrap());
    let mut enrich_out = BTreeMap::new();
    enrich_out.insert("tier".to_owned(), JsonSchema::kind("string"));
    enrich_out.insert("bonus".to_owned(), JsonSchema::kind("integer"));
    let wasi_manifest = WasiComponentManifestV1 {
        version: "1".to_owned(),
        artifact: WasiComponentArtifact {
            uri: "memory://enrich.wasm".to_owned(),
            digest: Sha256Digest::parse(compute_sha256_digest(&wasi_bytes)).unwrap(),
            media_type: "application/wasm-component".to_owned(),
            size_bytes: Some(wasi_bytes.len() as u64),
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
            effects: vec![],
            capabilities: vec![],
            secrets: vec![],
            determinism: CapabilityDeterminism::Deterministic,
            idempotency: CapabilityIdempotency::Idempotent,
            maturity: CapabilityMaturity::Stable,
            resources: None,
            runtimes: vec!["runtime.wasi".to_owned()],
            triggers: vec![],
        },
        limits: None,
    };
    let wasi_node = Arc::new(WasiNodeHandler::new(
        NodeContract::new(
            "wasm/enrich@1",
            JsonSchema::object(BTreeMap::new(), vec![]),
            JsonSchema::object(enrich_out, vec!["tier".to_owned(), "bonus".to_owned()]).closed(),
        ),
        wasi_manifest,
        wasi_bytes,
        wasm_host,
    ));

    // 4. Compose ALL THREE runtimes in ONE workflow!
    let wf = Workflow {
        input: None,
        schema: None,
        name: "CrossRuntimeChain".to_owned(),
        description: Some("Native Rust -> WASI 0.2 -> Remote gRPC with blob-v1".to_owned()),
        version: Some("1.0.0".to_owned()),
        trigger: None,
        steps: vec![
            Entry::Step(Step {
                name: "prep".to_owned(),
                node: "local/prepare@1".to_owned(),
                inputs: OrderedInputs::from([(
                    "amount".to_owned(),
                    json!("${request.body.amount}"),
                )]),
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
            }),
            Entry::Step(Step {
                name: "enrich".to_owned(),
                node: "wasm/enrich@1".to_owned(),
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
            }),
            Entry::Step(Step {
                name: "score".to_owned(),
                node: "py/score@1".to_owned(),
                inputs: OrderedInputs::from([
                    ("base".to_owned(), json!("${prep.base}")),
                    ("bonus".to_owned(), json!("${enrich.bonus}")),
                    ("blobText".to_owned(), json!("${prep.blobText}")),
                ]),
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
            }),
        ],
        result: Some(json!({
            "tier": "${enrich.tier}",
            "finalScore": "${score.finalScore}",
            "receivedBytes": "${score.receivedBytes}",
            "runtime": "${score.runtime}"
        })),
        response: None,
        tags: std::collections::BTreeMap::new(),
        timeout: None,
        never_store: false,
        continuous: false,
    };

    let mut builder = EngineBuilder::new()
        .node(native_node)
        .node(wasi_node)
        .workflow("workflows/cross-chain@1", wf);
    for h in grpc_handlers {
        builder = builder.node(h);
    }
    let (engine, _) = builder.build().unwrap();

    let out = engine
        .call_with_options(
            "workflows/cross-chain@1",
            json!({ "body": { "amount": 50 } }),
            CallOptions {
                run_id: Some("run_cross_1".to_owned()),
                ..CallOptions::default()
            },
        )
        .await
        .unwrap();

    assert_eq!(
        out,
        json!({
            "tier": "gold",
            "finalScore": 125,
            "receivedBytes": 512,
            "runtime": "grpc-python3"
        })
    );
    // Proof that ADR 0014 blob-v1 Claim-Check actually offloaded the 512B payload over the wire!
    assert!(saw_blob.load(Ordering::SeqCst));

    // 5. Verify gRPC structured NodeError round-trip
    let err = grpc_client
        .execute(
            "py/score@1",
            &json!({ "forceError": true }),
            "run_err",
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, "score_rejected");
    assert_eq!(err.message, "Risk threshold exceeded");

    // 6. Verify gRPC ExecuteStream frames
    let stream = grpc_client
        .execute_stream("py/score@1", &json!({}), "run_stream", None)
        .await
        .unwrap();
    let frames: Vec<StreamFrame> = stream.map(Result::unwrap).collect().await;
    assert_eq!(frames.len(), 4);
    assert!(matches!(frames[0], StreamFrame::Started));
    assert!(matches!(frames[1], StreamFrame::Progress { .. }));
    assert!(matches!(frames[2], StreamFrame::Partial(_)));
    assert!(matches!(frames[3], StreamFrame::Final(Ok(_))));

    server_task.abort();
    let _ = std::fs::remove_dir_all(&blob_dir);
}

#[tokio::test]
async fn grpc_runtime_client_connects_over_real_tcp_socket_when_enabled() {
    if std::env::var("BLOK_TEST_TCP_GRPC").as_deref() != Ok("1") {
        return;
    }
    let blob_dir = std::env::temp_dir().join(format!("blok-tcp-blob-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&blob_dir);
    std::fs::create_dir_all(&blob_dir).unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let incoming = tokio_stream::wrappers::TcpListenerStream::new(listener);
    let server = MockSidecarServer {
        blob_dir: blob_dir.clone(),
        saw_blob_sentinel: Arc::new(AtomicBool::new(false)),
        score_contract: score_contract(),
    };
    let server_task = tokio::spawn(async move {
        Server::builder()
            .add_service(NodeRuntimeServer::new(server))
            .serve_with_incoming(incoming)
            .await
            .unwrap();
    });

    let cfg = GrpcClientConfig::new("runtime.python3", format!("http://{addr}"));
    let client = GrpcRuntimeClient::connect(cfg).await.unwrap();
    let health = client.health().await.unwrap();
    assert!(health.serving);
    let out = client
        .execute(
            "py/score@1",
            &json!({ "base": 10, "bonus": 5, "blobText": "tcp" }),
            "tcp_run_1",
            None,
        )
        .await
        .unwrap();
    assert_eq!(out["finalScore"], 15);
    assert_eq!(out["runtime"], "grpc-python3");

    server_task.abort();
    let _ = std::fs::remove_dir_all(&blob_dir);
}
