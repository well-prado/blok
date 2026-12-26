//! What a handler says while it works (ADR 0072): `ctx.log`, what it prints where the language
//! lets the bootstrap see it, and `ctx.metrics`. Such a frame gets no reply and never waits.

use std::sync::Arc;

use blok_engine::{
    LogLevel, Logger, Measure, MeasureKind, NodeContext, NodeLine, NodeOrigin, SpanSink,
};
use serde_json::{Map, Value};

use super::output::forward_user_output;
use super::protocol::WorkerResponse;

const LOG: &str = "log";
const METRIC: &str = "metric";
/// A longer message is cut here, as a printed line is.
const MAX_MESSAGE_BYTES: usize = 64 * 1024;
const MAX_FIELDS_BYTES: usize = 64 * 1024;

/// Whether a call only says something: the host answers any other one.
pub(super) fn is_telling(call: &str) -> bool {
    call == LOG || call == METRIC
}

/// Where the lines and the metrics of one request go, kept until it ends, whether or not
/// somebody still waits for its answer.
pub(super) struct Teller {
    log: Arc<dyn Logger>,
    metrics: Arc<dyn SpanSink>,
    origin: NodeOrigin,
    runtime: String,
}

impl Teller {
    pub(super) fn of(ctx: &NodeContext, runtime: &str) -> Self {
        Self {
            log: Arc::clone(&ctx.log),
            metrics: Arc::clone(&ctx.metrics),
            origin: NodeOrigin::of(ctx),
            runtime: runtime.to_owned(),
        }
    }

    pub(super) fn tell(&self, frame: WorkerResponse) {
        if frame.call.as_deref() == Some(METRIC) {
            self.measure(&frame);
        } else {
            self.say(line_of(frame));
        }
    }

    fn say(&self, said: Said) {
        let line = NodeLine {
            level: said.level,
            message: said.message,
            fields: said.fields,
            origin: self.origin.clone(),
            runtime: self.runtime.clone(),
            printed: said.printed,
        };
        if let Some(line) = self.log.line(line) {
            forward_user_output(plain(&line).as_bytes(), &self.runtime);
        }
    }

    fn measure(&self, frame: &WorkerResponse) {
        let wrong = match measure_of(frame) {
            Ok(measure) => self.metrics.measure(measure),
            Err(why) => Some(why),
        };
        if let Some(why) = wrong {
            self.say(Said {
                level: LogLevel::Warn,
                message: format!("ctx.metrics: {why}"),
                fields: Map::new(),
                printed: false,
            });
        }
    }
}

/// Something said by a request that already ended (a timer it left behind): it names no run.
pub(super) fn tell_late(frame: WorkerResponse, runtime: &str) {
    if frame.call.as_deref() == Some(LOG) {
        forward_user_output(line_of(frame).message.as_bytes(), runtime);
    }
}

struct Said {
    level: LogLevel,
    message: String,
    fields: Map<String, Value>,
    printed: bool,
}

fn line_of(frame: WorkerResponse) -> Said {
    let mut message = frame.message.unwrap_or_default();
    if message.len() > MAX_MESSAGE_BYTES {
        message.truncate(message.floor_char_boundary(MAX_MESSAGE_BYTES));
    }
    let level = frame.level.as_ref().and_then(Value::as_str);
    Said {
        level: LogLevel::named(level.unwrap_or_default()),
        message,
        fields: fields_of(frame.fields),
        printed: frame.printed,
    }
}

/// The fields of a line: an object of up to 64 KiB, else only its size.
fn fields_of(fields: Option<Value>) -> Map<String, Value> {
    let Some(Value::Object(fields)) = fields else {
        return Map::new();
    };
    let bytes = serde_json::to_string(&fields).map_or(0, |text| text.len());
    if bytes <= MAX_FIELDS_BYTES {
        return fields;
    }
    Map::from_iter([("fieldsDroppedBytes".to_owned(), Value::from(bytes))])
}

fn measure_of(frame: &WorkerResponse) -> Result<Measure, String> {
    let name = frame.name.as_ref().and_then(Value::as_str);
    let name = name.ok_or("a metric needs a name")?.to_owned();
    let kind = match frame.kind.as_ref().and_then(Value::as_str) {
        Some("gauge") => MeasureKind::Gauge,
        Some("time") => MeasureKind::Time,
        _ => MeasureKind::Count,
    };
    let value = frame.value.as_ref().and_then(Value::as_f64);
    let value = value.ok_or_else(|| format!("{name} was given a value that is not a number"))?;
    let mut labels: Vec<(String, String)> = match &frame.labels {
        Some(Value::Object(labels)) => labels.iter().filter_map(label).collect(),
        _ => Vec::new(),
    };
    labels.sort_unstable();
    Ok(Measure {
        kind,
        name,
        value,
        labels,
    })
}

/// A label whose value is null is left out, as one that is not there.
fn label((name, value): (&String, &Value)) -> Option<(String, String)> {
    let text = match value {
        Value::Null => return None,
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    Some((name.clone(), text))
}

/// A line for a person, where no logger writes it (`blokctl run`, `blokctl test`).
fn plain(line: &NodeLine) -> String {
    if line.printed {
        return line.message.clone();
    }
    let mut text = format!(
        "[{}] {}: {}",
        line.level.as_str(),
        line.origin.node_id,
        line.message
    );
    if !line.fields.is_empty() {
        text.push(' ');
        text.push_str(&Value::Object(line.fields.clone()).to_string());
    }
    text
}
