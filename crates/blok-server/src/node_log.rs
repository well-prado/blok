//! The JSON line of what a node said (`ctx.log`, or a print of its handler): its run, step,
//! workflow and trace come from the host, its fields stay flat beside them (ADR 0072).

use blok_engine::{NodeLine, NodeOrigin};
use serde_json::{Map, Value, json};

/// Keys a log store reads as the time, the level or the text of a line.
const TIME: [&str; 5] = ["tsMs", "timestamp", "time", "ts", "@timestamp"];
const LEVEL: [&str; 4] = ["level", "severity", "lvl", "levelname"];
const TEXT: [&str; 3] = ["msg", "message", "body"];
/// Keys that say where a line comes from: only the host writes them.
const ORIGIN: [&str; 22] = [
    "app",
    "service",
    "project",
    "environment",
    "env",
    "replica",
    "instance",
    "host",
    "hostname",
    "source",
    "stream",
    "runtime",
    "workflow",
    "run_id",
    "runId",
    "step",
    "node",
    "attempt",
    "trace_id",
    "traceId",
    "span_id",
    "spanId",
];

/// The line as one JSON object. A print that is itself a JSON object (a logger of the app's own)
/// keeps its time, level and text.
pub(crate) fn json_line(service: &str, now_ms: u64, line: NodeLine) -> Value {
    let mut out = Map::new();
    out.insert("tsMs".to_owned(), json!(now_ms));
    out.insert("level".to_owned(), json!(line.level.as_str()));
    out.insert("service".to_owned(), json!(service));
    let own = line.printed.then(|| own_object(&line.message)).flatten();
    let is_own = own.is_some();
    if !is_own {
        out.insert("msg".to_owned(), json!(line.message));
    }
    out.insert("source".to_owned(), json!("handler"));
    out.insert("runtime".to_owned(), json!(line.runtime));
    name_origin(&mut out, line.origin);
    for (key, value) in own.into_iter().flatten().chain(line.fields) {
        add_field(&mut out, key, value, is_own);
    }
    Value::Object(out)
}

fn own_object(message: &str) -> Option<Map<String, Value>> {
    let message = message.trim();
    message
        .starts_with('{')
        .then(|| serde_json::from_str(message).ok())
        .flatten()
}

fn name_origin(out: &mut Map<String, Value>, origin: NodeOrigin) {
    let texts = [
        ("workflow", origin.workflow_id),
        ("run_id", origin.run_id),
        ("step", origin.step),
        ("trace_id", origin.trace_id),
    ];
    for (key, value) in texts {
        if let Some(value) = value {
            out.insert(key.to_owned(), Value::String(value));
        }
    }
    out.insert("node".to_owned(), Value::String(origin.node_id));
    out.insert("attempt".to_owned(), json!(origin.attempt));
}

/// A field under its own name, or under `field.<name>` when the host or the log store reads that
/// name for something else.
fn add_field(out: &mut Map<String, Value>, key: String, value: Value, is_own: bool) {
    let family = [&TIME[..], &LEVEL[..], &TEXT[..]]
        .into_iter()
        .find(|family| family.contains(&key.as_str()));
    match family {
        Some(family) if is_own => {
            for host in family.iter().filter(|name| **name != key) {
                if matches!(*host, "tsMs" | "level") {
                    out.remove(*host);
                }
            }
            out.insert(key, value);
        }
        Some(_) => {
            out.insert(format!("field.{key}"), value);
        }
        None if ORIGIN.contains(&key.as_str()) => {
            out.insert(format!("field.{key}"), value);
        }
        None => {
            out.insert(key, value);
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use blok_engine::LogLevel;

    use super::*;

    fn line(message: &str, fields: Value, printed: bool) -> Value {
        let Value::Object(fields) = fields else {
            unreachable!()
        };
        let line = NodeLine {
            level: LogLevel::Warn,
            message: message.to_owned(),
            fields,
            origin: NodeOrigin {
                workflow_id: Some("workflows/pay@1".to_owned()),
                run_id: Some("run-1".to_owned()),
                step: Some("charge".to_owned()),
                node_id: "pay/charge@1".to_owned(),
                attempt: 2,
                trace_id: Some("ab".repeat(16)),
            },
            runtime: "runtime.nodejs".to_owned(),
            printed,
        };
        json_line("shop", 7, line)
    }

    #[test]
    fn a_line_names_its_run_and_keeps_its_fields_flat() {
        assert_eq!(
            line("charged", json!({ "cents": 990 }), false),
            json!({
                "tsMs": 7, "level": "warn", "service": "shop", "msg": "charged",
                "source": "handler", "runtime": "runtime.nodejs", "workflow": "workflows/pay@1",
                "run_id": "run-1", "step": "charge", "node": "pay/charge@1", "attempt": 2,
                "trace_id": "ab".repeat(16), "cents": 990,
            })
        );
    }

    #[test]
    fn a_field_never_replaces_what_the_host_says() {
        let line = line(
            "x",
            json!({ "run_id": "forged", "level": "debug", "msg": "y" }),
            false,
        );
        assert_eq!(line["run_id"], "run-1");
        assert_eq!(line["level"], "warn");
        assert_eq!(line["msg"], "x");
        assert_eq!(line["field.run_id"], "forged");
        assert_eq!(line["field.level"], "debug");
        assert_eq!(line["field.msg"], "y");
    }

    #[test]
    fn a_printed_object_keeps_its_own_time_level_and_text() {
        let own = r#"{"severity":"error","time":3,"message":"hi","runId":"other","n":1}"#;
        let line = line(own, json!({}), true);
        assert_eq!(line["severity"], "error");
        assert_eq!(line.get("level"), None);
        assert_eq!(line["time"], 3);
        assert_eq!(line.get("tsMs"), None);
        assert_eq!(line["message"], "hi");
        assert_eq!(line.get("msg"), None);
        assert_eq!(line["n"], 1);
        assert_eq!(line["run_id"], "run-1");
        assert_eq!(line["field.runId"], "other");
    }

    #[test]
    fn a_printed_text_is_the_message() {
        assert_eq!(line("{oops", json!({}), true)["msg"], "{oops");
    }
}
