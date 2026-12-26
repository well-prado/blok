//! What a node says while it works: its log lines (`ctx.log`, and what it prints) and its own
//! metrics (`ctx.metrics`), with the call that said it (ADR 0072).

use serde_json::{Map, Value};

use crate::context::NodeContext;

/// The call of a node a line or a measure comes from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NodeOrigin {
    /// The workflow of the run, not of a sub-workflow the step is in.
    pub workflow_id: Option<String>,
    pub run_id: Option<String>,
    /// The step's path in the run.
    pub step: Option<String>,
    pub node_id: String,
    pub attempt: u32,
    /// The run's W3C trace, 32 lowercase hex.
    pub trace_id: Option<String>,
}

impl NodeOrigin {
    pub fn of(ctx: &NodeContext) -> Self {
        let trace_id = ctx.traceparent.as_deref().and_then(|t| t.split('-').nth(1));
        Self {
            workflow_id: ctx.workflow_id.clone(),
            run_id: ctx.run_id.clone(),
            step: ctx.step_key.clone(),
            node_id: ctx.contract.id.clone(),
            attempt: ctx.attempt,
            trace_id: trace_id.map(str::to_owned),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Debug,
    Info,
    Warn,
    Error,
}

impl LogLevel {
    /// The level a worker names; one it does not know is `Info`.
    pub fn named(name: &str) -> Self {
        match name {
            "debug" => Self::Debug,
            "warn" => Self::Warn,
            "error" => Self::Error,
            _ => Self::Info,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }
}

/// One line of a node.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeLine {
    pub level: LogLevel,
    pub message: String,
    pub fields: Map<String, Value>,
    pub origin: NodeOrigin,
    /// The runtime of the handler (`runtime.nodejs`).
    pub runtime: String,
    /// An ordinary `console.log` or `print`, not `ctx.log`.
    pub printed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeasureKind {
    /// Adds to a counter.
    Count,
    /// Sets the value a gauge has now.
    Gauge,
    /// Puts a time in milliseconds in a histogram.
    Time,
}

/// One value a node measured.
#[derive(Debug, Clone, PartialEq)]
pub struct Measure {
    pub kind: MeasureKind,
    pub name: String,
    pub value: f64,
    /// Label names and values, sorted by name.
    pub labels: Vec<(String, String)>,
}
