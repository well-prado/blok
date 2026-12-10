//! Tonic gRPC client for `blok.runtime.v1.NodeRuntime` (`Execute`, `ExecuteStream`, `Health`, `ListNodes`).

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use blok_domain::{BlokError, ErrorCategory, NodeContract};
use blok_engine::NodeHandler;
use blok_proto::v1::node_runtime_client::NodeRuntimeClient;
use blok_proto::v1::{
    ExecuteOptions, ExecuteRequest, HealthRequest, ListNodesRequest, NodeRef, RuntimeState,
    StepInfo, TriggerInfo, WorkflowInfo, execute_event, health_response,
};
use blok_proto::{blok_error_from_proto, contract_from_descriptor};
use futures::{Stream, StreamExt};
use serde_json::Value;
use tonic::transport::{Channel, Endpoint};

use crate::blob::{BLOB_V1_CAPABILITY, BlobConfig, BlobOffloader};
use crate::handler::GrpcNodeHandler;

/// Configuration for connecting to a language SDK gRPC sidecar.
#[derive(Debug, Clone)]
pub struct GrpcClientConfig {
    pub runtime_kind: String,
    pub endpoint: String,
    pub default_timeout_ms: u64,
    pub max_message_bytes: usize,
    pub blob: Option<BlobConfig>,
}

impl GrpcClientConfig {
    pub fn new(runtime_kind: impl Into<String>, endpoint: impl Into<String>) -> Self {
        Self {
            runtime_kind: runtime_kind.into(),
            endpoint: endpoint.into(),
            default_timeout_ms: 30_000,
            max_message_bytes: 16 * 1024 * 1024,
            blob: None,
        }
    }
}

/// Reflected metadata returned by `ListNodes`.
#[derive(Debug, Clone)]
pub struct DiscoveredRuntime {
    pub sdk_name: String,
    pub sdk_version: String,
    pub proto_version: String,
    pub capabilities: BTreeSet<String>,
    pub contracts: Vec<NodeContract>,
}

/// Health snapshot returned by `Health`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeHealth {
    pub serving: bool,
    pub sdk_version: String,
    pub registered_nodes: Vec<String>,
}

/// Normalized streaming event yielded by `ExecuteStream`.
#[derive(Debug, Clone)]
pub enum StreamFrame {
    Started,
    Log { level: String, message: String },
    Progress { percent: f64, phase: String },
    Partial(Value),
    Final(Result<Value, BlokError>),
}

/// Shared, cheaply-clonable Tonic gRPC runtime client.
#[derive(Clone)]
pub struct GrpcRuntimeClient {
    config: Arc<GrpcClientConfig>,
    channel: Channel,
    offloader: Option<Arc<BlobOffloader>>,
    supports_blob: Arc<std::sync::atomic::AtomicBool>,
}

impl std::fmt::Debug for GrpcRuntimeClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GrpcRuntimeClient")
            .field("runtime_kind", &self.config.runtime_kind)
            .field("endpoint", &self.config.endpoint)
            .finish_non_exhaustive()
    }
}

impl GrpcRuntimeClient {
    /// Connects to a remote gRPC sidecar endpoint (e.g. `http://127.0.0.1:9007`).
    pub async fn connect(config: GrpcClientConfig) -> Result<Self, BlokError> {
        let endpoint = Endpoint::from_shared(config.endpoint.clone())
            .map_err(|err| {
                BlokError::new(
                    "grpc_invalid_endpoint",
                    format!("Invalid gRPC endpoint \"{}\": {err}", config.endpoint),
                    &config.runtime_kind,
                    ErrorCategory::Configuration,
                )
            })?
            .connect_timeout(Duration::from_secs(5))
            .tcp_keepalive(Some(Duration::from_secs(30)))
            .http2_keep_alive_interval(Duration::from_secs(30))
            .keep_alive_timeout(Duration::from_secs(10));
        let channel = endpoint.connect().await.map_err(|err| {
            BlokError::new(
                "grpc_connect_failed",
                format!(
                    "Failed to connect to {} sidecar at {}: {err}",
                    config.runtime_kind, config.endpoint
                ),
                &config.runtime_kind,
                ErrorCategory::Dependency,
            )
        })?;
        Ok(Self::from_channel(config, channel))
    }

    /// Constructs a client over an existing `tonic::transport::Channel` (useful for tests/TLS).
    pub fn from_channel(config: GrpcClientConfig, channel: Channel) -> Self {
        let offloader = config
            .blob
            .clone()
            .map(|cfg| Arc::new(BlobOffloader::new(cfg)));
        Self {
            config: Arc::new(config),
            channel,
            offloader,
            supports_blob: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    pub fn runtime_kind(&self) -> &str {
        &self.config.runtime_kind
    }

    fn client(&self) -> NodeRuntimeClient<Channel> {
        NodeRuntimeClient::new(self.channel.clone())
            .max_decoding_message_size(self.config.max_message_bytes)
            .max_encoding_message_size(self.config.max_message_bytes)
    }

    /// Queries the sidecar's `Health` RPC.
    pub async fn health(&self) -> Result<RuntimeHealth, BlokError> {
        let mut req = tonic::Request::new(HealthRequest {
            service: String::new(),
        });
        req.set_timeout(Duration::from_millis(self.config.default_timeout_ms));
        let resp = self
            .client()
            .health(req)
            .await
            .map_err(|status| map_tonic_status(&status, &self.config.runtime_kind))?
            .into_inner();
        Ok(RuntimeHealth {
            serving: resp.status == i32::from(health_response::Status::Serving),
            sdk_version: resp.sdk_version,
            registered_nodes: resp.registered_nodes,
        })
    }

    /// Queries `ListNodes`, updating advertised capability flags (including `blob-v1`).
    pub async fn list_nodes(&self) -> Result<DiscoveredRuntime, BlokError> {
        let mut req = tonic::Request::new(ListNodesRequest {});
        req.set_timeout(Duration::from_millis(self.config.default_timeout_ms));
        let resp = self
            .client()
            .list_nodes(req)
            .await
            .map_err(|status| map_tonic_status(&status, &self.config.runtime_kind))?
            .into_inner();

        let capabilities: BTreeSet<String> = resp.capabilities.into_iter().collect();
        self.supports_blob.store(
            capabilities.contains(BLOB_V1_CAPABILITY),
            std::sync::atomic::Ordering::Relaxed,
        );

        let contracts = resp.nodes.iter().map(contract_from_descriptor).collect();
        Ok(DiscoveredRuntime {
            sdk_name: resp.sdk_name,
            sdk_version: resp.sdk_version,
            proto_version: resp.proto_version,
            capabilities,
            contracts,
        })
    }

    /// Discovers every node exposed by the sidecar and wraps each as a `blok_engine::NodeHandler`.
    pub async fn discover_handlers(&self) -> Result<Vec<Arc<dyn NodeHandler>>, BlokError> {
        let discovered = self.list_nodes().await?;
        let handlers = discovered
            .contracts
            .into_iter()
            .map(|contract| {
                Arc::new(GrpcNodeHandler::new(contract, self.clone())) as Arc<dyn NodeHandler>
            })
            .collect();
        Ok(handlers)
    }

    /// Executes a single node over unary gRPC `Execute` (with deadline + optional `blob-v1` offload).
    pub async fn execute(
        &self,
        node_name: &str,
        input: &Value,
        run_id: &str,
        timeout_ms: Option<u64>,
    ) -> Result<Value, BlokError> {
        let deadline_ms = timeout_ms.unwrap_or(self.config.default_timeout_ms);
        let (req_msg, _blob_guard) =
            self.build_execute_request(node_name, input, run_id, deadline_ms, false)?;
        let mut request = tonic::Request::new(req_msg);
        request.set_timeout(Duration::from_millis(deadline_ms));

        let resp = self
            .client()
            .execute(request)
            .await
            .map_err(|status| map_tonic_status(&status, node_name))?
            .into_inner();

        decode_execute_response(&resp, node_name, self.offloader.as_deref())
    }

    /// Executes a node over server-streaming gRPC `ExecuteStream`.
    pub async fn execute_stream(
        &self,
        node_name: &str,
        input: &Value,
        run_id: &str,
        timeout_ms: Option<u64>,
    ) -> Result<impl Stream<Item = Result<StreamFrame, BlokError>> + Send + 'static, BlokError>
    {
        let deadline_ms = timeout_ms.unwrap_or(self.config.default_timeout_ms);
        let (req_msg, blob_guard) =
            self.build_execute_request(node_name, input, run_id, deadline_ms, true)?;
        let mut request = tonic::Request::new(req_msg);
        request.set_timeout(Duration::from_millis(deadline_ms));

        let stream = self
            .client()
            .execute_stream(request)
            .await
            .map_err(|status| map_tonic_status(&status, node_name))?
            .into_inner();

        let owned_node = node_name.to_owned();
        let offloader = self.offloader.clone();
        Ok(stream.map(move |item| {
            let _keep_alive = &blob_guard;
            match item {
                Ok(event) => Ok(decode_stream_event(
                    event,
                    &owned_node,
                    offloader.as_deref(),
                )),
                Err(status) => Err(map_tonic_status(&status, &owned_node)),
            }
        }))
    }

    fn build_execute_request(
        &self,
        node_name: &str,
        input: &Value,
        run_id: &str,
        deadline_ms: u64,
        stream_logs: bool,
    ) -> Result<(ExecuteRequest, Option<crate::blob::BlobGuard>), BlokError> {
        let raw_json = serde_json::to_vec(input)
            .map_err(|err| BlokError::invalid_input(err.to_string(), node_name))?;
        let (inputs, guard) = if self
            .supports_blob
            .load(std::sync::atomic::Ordering::Relaxed)
            && let Some(offloader) = &self.offloader
        {
            offloader.maybe_offload_guarded(run_id, raw_json, node_name)?
        } else {
            (raw_json, None)
        };

        Ok((
            ExecuteRequest {
                node: Some(NodeRef {
                    name: node_name.to_owned(),
                    r#type: self.config.runtime_kind.clone(),
                    version: String::new(),
                }),
                inputs,
                step: Some(StepInfo {
                    name: node_name.to_owned(),
                    index: 0,
                    total: 1,
                    depth: 0,
                }),
                trigger: Some(TriggerInfo {
                    body: Vec::new(),
                    headers: HashMap::new(),
                    params: HashMap::new(),
                    query: HashMap::new(),
                    cookies: HashMap::new(),
                    method: String::new(),
                    url: String::new(),
                    base_url: String::new(),
                    trigger_kind: "engine".to_owned(),
                }),
                state: Some(RuntimeState {
                    previous_output: Vec::new(),
                    vars: Vec::new(),
                    env: HashMap::new(),
                }),
                workflow: Some(WorkflowInfo {
                    run_id: run_id.to_owned(),
                    name: String::new(),
                    path: String::new(),
                    version: String::new(),
                    started_at: None,
                }),
                options: Some(ExecuteOptions {
                    deadline_ms: i64::try_from(deadline_ms).unwrap_or(i64::MAX),
                    stream_logs,
                    capture_metrics: true,
                    hints: HashMap::new(),
                }),
            },
            guard,
        ))
    }
}

fn decode_execute_response(
    resp: &blok_proto::v1::ExecuteResponse,
    node_name: &str,
    offloader: Option<&BlobOffloader>,
) -> Result<Value, BlokError> {
    if !resp.success {
        return Err(resp.error.as_ref().map_or_else(
            || {
                BlokError::unexpected(
                    "Remote runtime node failed without error payload.",
                    node_name,
                )
            },
            |proto_err| blok_error_from_proto(proto_err, node_name),
        ));
    }
    if resp.data.is_empty() {
        return Ok(Value::Null);
    }
    let resolved = if let Some(off) = offloader {
        BlobOffloader::resolve_if_sentinel(off.dir(), &resp.data)
            .map_err(|err| BlokError::invalid_output(err, node_name))?
    } else {
        resp.data.clone()
    };
    serde_json::from_slice::<Value>(&resolved).map_err(|err| {
        BlokError::invalid_output(
            format!("Remote runtime node returned invalid JSON: {err}"),
            node_name,
        )
    })
}

fn decode_stream_event(
    event: blok_proto::v1::ExecuteEvent,
    node_name: &str,
    offloader: Option<&BlobOffloader>,
) -> StreamFrame {
    match event.event {
        Some(execute_event::Event::Started(_)) => StreamFrame::Started,
        Some(execute_event::Event::Log(line)) => StreamFrame::Log {
            level: line.level,
            message: line.message,
        },
        Some(execute_event::Event::Progress(p)) => StreamFrame::Progress {
            percent: p.percent,
            phase: p.phase,
        },
        Some(execute_event::Event::Partial(p)) => {
            let val = serde_json::from_slice(&p.snapshot_json).unwrap_or(Value::Null);
            StreamFrame::Partial(val)
        }
        Some(execute_event::Event::Final(resp)) => {
            StreamFrame::Final(decode_execute_response(&resp, node_name, offloader))
        }
        None => StreamFrame::Final(Err(BlokError::unexpected(
            "Empty ExecuteEvent frame received from gRPC stream.",
            node_name,
        ))),
    }
}

fn map_tonic_status(status: &tonic::Status, node_name: &str) -> BlokError {
    match status.code() {
        tonic::Code::DeadlineExceeded => BlokError::timeout(node_name),
        tonic::Code::Unavailable => BlokError::new(
            "grpc_unavailable",
            format!(
                "Runtime sidecar unavailable for \"{node_name}\": {}",
                status.message()
            ),
            node_name,
            ErrorCategory::Dependency,
        ),
        tonic::Code::NotFound => BlokError::new(
            "grpc_node_not_found",
            format!(
                "Node \"{node_name}\" not registered on sidecar: {}",
                status.message()
            ),
            node_name,
            ErrorCategory::NotFound,
        ),
        tonic::Code::InvalidArgument => BlokError::invalid_input(status.message(), node_name),
        tonic::Code::PermissionDenied | tonic::Code::Unauthenticated => {
            BlokError::forbidden(node_name, status.message())
        }
        _ => BlokError::new(
            "grpc_protocol_error",
            format!(
                "gRPC error ({:?}) for \"{node_name}\": {}",
                status.code(),
                status.message()
            ),
            node_name,
            ErrorCategory::Protocol,
        ),
    }
}
