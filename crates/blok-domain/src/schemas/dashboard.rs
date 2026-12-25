//! The v1 schema of a dashboard, `dashboards/<name>.json`: the panels Studio draws from the
//! app's metrics, logs and runs (CLOUD-12), and what `blokctl obs import-grafana` writes.

use serde_json::{Value, json};

use super::{boolean, closed, document, schema_key, string, strings};

/// The panel kinds Studio draws.
pub const DASHBOARD_PANEL_TYPES: &[&str] = &[
    "timeseries",
    "stat",
    "gauge",
    "table",
    "bar",
    "logs",
    "runs",
    "text",
];

/// The v1 dashboard schema.
pub fn dashboard_v1() -> Value {
    let mut doc = document(
        "dashboard",
        "BLOK dashboard (dashboards/<name>.json), schema v1",
        "A dashboard Studio draws without Grafana: panels on a 24-column grid, each with PromQL \
         queries on the app's metrics (the Prometheus HTTP API under /__blok/api/metrics), a \
         search of its logs or a list of its runs. blokctl obs add dashboards --backend blok \
         writes the BLOK overview; blokctl obs import-grafana converts a Grafana dashboard.",
    );
    doc.insert("type".to_owned(), json!("object"));
    doc.insert("additionalProperties".to_owned(), json!(false));
    doc.insert("required".to_owned(), json!(["title", "panels"]));
    doc.insert(
        "properties".to_owned(),
        json!({
            "$schema": schema_key(),
            "title": string("The dashboard's title."),
            "description": string("What the dashboard is for."),
            "refresh": string("How often Studio reloads the panels (10s, 1m; off or absent: never)."),
            "time": closed(
                "The range shown when the dashboard opens.",
                json!({
                    "from": string("Start: now-1h, now-24h, or an RFC 3339 time."),
                    "to": string("End: now, or an RFC 3339 time.")
                }),
                &["from", "to"],
            ),
            "variables": { "type": "array", "items": variable(), "description": "Values the user picks above the panels; a query reads one as $name, ${name} or [[name]]." },
            "panels": { "type": "array", "items": panel(), "description": "The panels." }
        }),
    );
    Value::Object(doc)
}

fn variable() -> Value {
    closed(
        "One variable.",
        json!({
            "name": string("The name queries read it by."),
            "type": { "type": "string", "enum": ["query", "custom", "interval", "constant"], "description": "query: options from a PromQL query (or label_values(metric, label)); custom and interval: the listed options; constant: one fixed value." },
            "label": string("The label shown instead of the name."),
            "query": string("A query variable's PromQL, or label_values(metric, label)."),
            "options": strings("The options of a custom, interval or constant variable."),
            "default": string("The value picked when the dashboard opens."),
            "multi": boolean("Several values may be picked; a query reads them as (a|b)."),
            "includeAll": boolean("An All option, read as .* by a query.")
        }),
        &["name", "type"],
    )
}

fn panel() -> Value {
    closed(
        "One panel.",
        json!({
            "id": { "type": "integer", "minimum": 1, "description": "Unique in the dashboard." },
            "title": string("The panel's title."),
            "type": { "type": "string", "enum": DASHBOARD_PANEL_TYPES, "description": "timeseries: lines over the range; stat, gauge, bar and table: each series' value at the end of the range; logs: a search of the app's logs; runs: the app's latest runs; text: content alone." },
            "description": string("Shown under the title."),
            "queries": { "type": "array", "items": query(), "description": "PromQL queries of a metric panel; a logs panel's first query, and each query of a panel with the source logs, is a search text." },
            "unit": string("The values' unit, as Grafana names them: short, none, percent, percentunit, ms, s, bytes, reqps, ops."),
            "decimals": { "type": "integer", "minimum": 0, "maximum": 10, "description": "Decimals shown." },
            "min": { "type": "number", "description": "A gauge's lowest value." },
            "max": { "type": "number", "description": "A gauge's highest value." },
            "noValue": string("Shown when a query returns no series (0 for a count)."),
            "thresholds": { "type": "array", "items": threshold(), "description": "Colors by value: a value takes the color of the highest step at or below it." },
            "content": string("A text panel's markdown."),
            "options": closed(
                "Filters of a logs or runs panel, and what a metric panel draws from the logs.",
                json!({
                    "source": { "type": "string", "enum": ["logs"], "description": "logs: a timeseries, stat, gauge, bar or table panel counts the app's log lines instead of querying its metrics; each query's expr is then a search text." },
                    "by": string("With source logs: one series per value of this field (level, app, environment, replica, source, run_id) or label."),
                    "sum": string("With source logs: adds up this label's number (durationMs) instead of counting lines."),
                    "every": string("With source logs: the time each point of a timeseries covers (1h, 5m); by the shown range when absent."),
                    "level": string("Logs: only this level (error, warn, info, debug)."),
                    "app": string("Logs: only this app."),
                    "workflow": string("Runs: only this workflow."),
                    "status": string("Runs: only this status."),
                    "limit": { "type": "integer", "minimum": 1, "maximum": 1000, "description": "Lines or runs shown (50 when absent); with source logs, the series shown, most lines first (20 when absent, at most 100)." }
                }),
                &[],
            ),
            "grid": closed(
                "The panel's place on the 24-column grid; a row is 30px high.",
                json!({
                    "x": { "type": "integer", "minimum": 0, "maximum": 23, "description": "First column." },
                    "y": { "type": "integer", "minimum": 0, "description": "First row." },
                    "w": { "type": "integer", "minimum": 1, "maximum": 24, "description": "Columns wide." },
                    "h": { "type": "integer", "minimum": 1, "description": "Rows high." }
                }),
                &["x", "y", "w", "h"],
            )
        }),
        &["id", "title", "type", "grid"],
    )
}

fn query() -> Value {
    closed(
        "One query.",
        json!({
            "expr": string("PromQL (the subset the metrics backend answers; anything else shows the backend's unsupported_query error in the panel), or the search text of a panel that reads the logs."),
            "legend": string("Names each series from its labels: {{workflow}} {{status}}.")
        }),
        &["expr"],
    )
}

fn threshold() -> Value {
    closed(
        "One step.",
        json!({
            "value": { "anyOf": [{ "type": "number" }, { "type": "null" }], "description": "Where the step starts; null for the base step." },
            "color": string("A CSS color or a Grafana color name (green, red, dark-red).")
        }),
        &["value", "color"],
    )
}
