//! The JSON Schema of `alerts/rules.json`, published as `schemas/v1/alert-rules.schema.json`.

use blok_domain::schemas::{DIALECT, schema_id_v1};
use serde_json::{Value, json};

/// Where an app keeps its alert rules.
pub const RULES_FILE: &str = "alerts/rules.json";
/// The schema's file stem (`alert-rules.schema.json`).
pub const RULES_SCHEMA_NAME: &str = "alert-rules";

fn duration(description: &str) -> Value {
    json!({
        "type": "string",
        "pattern": "^(0|([0-9]+(ms|s|m|h|d|w|y))+)$",
        "description": description
    })
}

fn notify_target() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["via"],
        "properties": {
            "via": { "enum": ["mail", "notifications", "webhooks"],
                "description": "The block that delivers it: @blok/mail, @blok/notifications or @blok/webhooks." },
            "to": { "type": "string", "description": "via mail: the e-mail address; via notifications: the user id." },
            "url": { "type": "string", "description": "via webhooks: the endpoint the signed POST goes to." },
            "channels": { "type": "array", "items": { "enum": ["in_app", "email", "sms", "push", "chat"] },
                "description": "via notifications: the channels to try (the user's preferences still apply)." },
            "workflow": { "type": "string", "description": "The workflow that delivers it (default workflows/alerts/notify@1)." },
            "sendResolved": { "type": "boolean", "description": "Whether the alert's end is notified too (default true)." }
        }
    })
}

fn rule() -> Value {
    let labels = json!({ "type": "object", "additionalProperties": { "type": "string" } });
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["alert", "expr"],
        "properties": {
            "alert": { "type": "string", "pattern": "^[a-zA-Z_][a-zA-Z0-9_]*$", "description": "The alert's name (its alertname label)." },
            "expr": { "type": "string", "description": "PromQL: every sample it returns is an alert." },
            "for": duration("How long a sample must keep showing before the alert fires (pending until then)."),
            "keepFiringFor": duration("How long a firing alert keeps firing after its sample stops showing."),
            "severity": { "enum": ["critical", "warning", "info"], "description": "Its severity label." },
            "labels": { "description": "Labels added to the alert; values may use {{ $labels.x }} and {{ $value }}.", "allOf": [labels] },
            "annotations": { "description": "summary, description, runbook_url...; templated with {{ $labels.x }}, {{ $value | humanize }}.", "allOf": [labels] },
            "repeatInterval": duration("How often a firing alert is notified again (default 4h)."),
            "notify": { "type": "array", "items": { "$ref": "#/$defs/notifyTarget" },
                "description": "Where it is delivered (default: the group's, else defaults.notify)." }
        }
    })
}

/// The v1 schema of `alerts/rules.json`.
pub fn rules_schema_v1() -> Value {
    json!({
        "$schema": DIALECT,
        "$id": schema_id_v1(RULES_SCHEMA_NAME),
        "title": "BLOK alert rules",
        "description": "alerts/rules.json: alert rules evaluated inside BLOK and delivered through the app's @blok/mail, @blok/notifications or @blok/webhooks blocks (ADR 0047).",
        "type": "object",
        "additionalProperties": false,
        "required": ["groups"],
        "properties": {
            "$schema": { "type": "string" },
            "defaults": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "interval": duration("How often each group is evaluated (default 1m)."),
                    "repeatInterval": duration("How often a firing alert is notified again (default 4h)."),
                    "workflow": { "type": "string", "description": "The notify workflow (default workflows/alerts/notify@1)." },
                    "notify": { "type": "array", "items": { "$ref": "#/$defs/notifyTarget" } },
                    "externalLabels": { "type": "object", "additionalProperties": { "type": "string" },
                        "description": "Labels every alert gets ({{ $externalLabels.x }})." }
                }
            },
            "groups": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["name", "rules"],
                    "properties": {
                        "name": { "type": "string", "minLength": 1 },
                        "interval": duration("How often this group is evaluated."),
                        "notify": { "type": "array", "items": { "$ref": "#/$defs/notifyTarget" } },
                        "rules": { "type": "array", "minItems": 1, "items": { "$ref": "#/$defs/rule" } }
                    }
                }
            }
        },
        "$defs": { "rule": rule(), "notifyTarget": notify_target() }
    })
}
