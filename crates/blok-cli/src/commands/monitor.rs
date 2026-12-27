//! `blokctl monitor` — real-time terminal monitor connecting to a running Blok 3 server
//! (`/__blok/health`, `/__blok/metrics`, `/__blok/runs`, `/metrics`, `/ready`).

use std::fmt::Write as _;
use std::time::Duration;

use blok_domain::{BlokError, ErrorCategory};
use serde_json::Value;

/// Options for `blokctl monitor`.
#[derive(Debug, Clone)]
pub struct MonitorOptions {
    pub host: String,
    pub token: Option<String>,
    pub interval_secs: u64,
    pub once: bool,
}

/// Fetches a live telemetry snapshot from a running Blok server and formats a terminal dashboard.
pub async fn fetch_monitor_snapshot(
    client: &reqwest::Client,
    host: &str,
    token: Option<&str>,
) -> Result<String, BlokError> {
    let base = host.trim_end_matches('/');
    let health = get_json(client, &format!("{base}/health"), token).await?;
    let studio_health = get_json(client, &format!("{base}/__blok/health"), token)
        .await
        .ok();
    let metrics = get_json(client, &format!("{base}/__blok/metrics"), token)
        .await
        .ok();
    let runs = get_json(client, &format!("{base}/__blok/runs?limit=10"), token)
        .await
        .ok();
    let prom_text = get_text(client, &format!("{base}/metrics"), token)
        .await
        .ok();
    let ready = get_ready(client, &format!("{base}/ready")).await;

    Ok(render_monitor_view(
        base,
        &health,
        studio_health.as_ref(),
        metrics.as_ref(),
        runs.as_ref(),
        prom_text.as_deref(),
        ready.as_ref(),
    ))
}

/// `blokctl monitor [--host http://127.0.0.1:3000] [--token <bearer>] [--interval 2] [--once]`.
pub async fn cmd_monitor(opts: &MonitorOptions) -> Result<String, BlokError> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|e| {
            BlokError::unexpected(format!("http client init failed: {e}"), "cli.monitor")
        })?;

    if opts.once {
        return fetch_monitor_snapshot(&client, &opts.host, opts.token.as_deref()).await;
    }

    let period = Duration::from_secs(opts.interval_secs.max(1));
    loop {
        let frame = fetch_monitor_snapshot(&client, &opts.host, opts.token.as_deref()).await?;
        print!("\x1b[2J\x1b[H{frame}");
        tokio::select! {
            () = tokio::time::sleep(period) => {},
            _ = tokio::signal::ctrl_c() => break,
        }
    }
    Ok("Monitor stopped.\n".to_owned())
}

fn render_monitor_view(
    base: &str,
    health: &Value,
    studio_health: Option<&Value>,
    metrics: Option<&Value>,
    runs: Option<&Value>,
    prom_text: Option<&str>,
    ready: Option<&Value>,
) -> String {
    let mut out = String::new();
    let status = health["status"].as_str().unwrap_or("unknown");
    let wf_count = health["workflows"].as_u64().unwrap_or(0);
    let nodes_count = studio_health
        .and_then(|s| s["nodes"].as_u64())
        .map_or_else(|| "-".to_owned(), |n| n.to_string());
    let engine = studio_health
        .and_then(|s| s["engine"].as_str())
        .unwrap_or("rust");

    let _ = writeln!(
        &mut out,
        "Blok 3 Live Monitor — {base}\n\
         ======================================================================\n\
         Status: {status} | Engine: {engine} | Workflows: {wf_count} | Nodes: {nodes_count}"
    );

    if let Some(ready) = ready {
        append_ready(&mut out, ready);
    }

    if let Some(m) = metrics {
        let total = m["totalRuns"].as_u64().unwrap_or(0);
        let ok = m["succeeded"].as_u64().unwrap_or(0);
        let fail = m["failed"].as_u64().unwrap_or(0);
        let avg = m["avgDurationMs"].as_f64().unwrap_or(0.0);
        // A run that waits has neither passed nor failed yet.
        let open = m["open"].as_u64().unwrap_or(0);
        let ended = total.saturating_sub(open);
        #[allow(clippy::cast_precision_loss)]
        let rate = if ended > 0 {
            (ok as f64 / ended as f64) * 100.0
        } else {
            100.0
        };
        let _ = writeln!(
            &mut out,
            "Runs: {total} total ({ok} ok / {fail} failed / {open} open, {rate:.1}% success) | Avg latency: {avg:.2} ms"
        );
    }

    if let Some(prom) = prom_text {
        let series = prom
            .lines()
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .count();
        let _ = writeln!(
            &mut out,
            "Prometheus /metrics: ACTIVE ({series} sample lines)"
        );
        for line in prom
            .lines()
            .filter(|l| WATCHED.iter().any(|family| l.starts_with(family)))
            .take(12)
        {
            let _ = writeln!(&mut out, "  {line}");
        }
    } else {
        out.push_str("Prometheus /metrics: off (enable with `blokctl obs add metrics`)\n");
    }

    if let Some(list) = runs.and_then(|r| r["runs"].as_array()) {
        append_recent_runs(&mut out, list);
    }
    out
}

/// The `/metrics` families the monitor prints: outcomes, errors, stuck runs and lost telemetry.
const WATCHED: &[&str] = &[
    "blok_workflow_runs_total{",
    "blok_node_errors_total{",
    "blok_durable_runs{",
    "blok_durable_runs_orphaned{",
    "blok_durable_run_due_lag_seconds{",
    "blok_journal_up{",
    "blok_trace_writer_rows_dropped_total{",
    "blok_trace_writer_rows_failed_total{",
    "blok_otlp_spans_dropped_total{",
];

/// `Ready: <status> | <check>: <verdict> ...` from `/ready`'s body.
fn append_ready(out: &mut String, ready: &Value) {
    let _ = write!(
        out,
        "Ready: {}",
        ready["status"].as_str().unwrap_or("unknown")
    );
    for (name, verdict) in ready["checks"].as_object().into_iter().flatten() {
        let _ = write!(out, " | {name}: {}", verdict.as_str().unwrap_or("?"));
    }
    out.push('\n');
}

/// `/ready`'s body, `503` included (it says what failed); `None` when the server has no `/ready`.
async fn get_ready(client: &reqwest::Client, url: &str) -> Option<Value> {
    let resp = client.get(url).send().await.ok()?;
    if resp.status().as_u16() == 404 {
        return None;
    }
    resp.json().await.ok()
}

fn append_recent_runs(out: &mut String, list: &[Value]) {
    out.push_str("\nRecent Runs:\n");
    if list.is_empty() {
        out.push_str("  (no runs recorded yet)\n");
        return;
    }
    for r in list.iter().take(10) {
        let id = r["runId"].as_str().unwrap_or("-");
        let wf = r["workflowId"].as_str().unwrap_or("-");
        // An app older than BLOK-422 says only `ok`.
        let old = if r["ok"] == true {
            "completed"
        } else {
            "failed"
        };
        let st = r["status"].as_str().unwrap_or(old);
        let ms = r["durationMs"].as_f64().unwrap_or(0.0);
        let err = r["errorCode"].as_str().unwrap_or("");
        let _ = writeln!(out, "  {st:<11} {id:<24} {wf:<28} {ms:>7.2}ms  {err}");
    }
}

async fn get_json(
    client: &reqwest::Client,
    url: &str,
    token: Option<&str>,
) -> Result<Value, BlokError> {
    let text = get_text(client, url, token).await?;
    serde_json::from_str(&text).map_err(|e| {
        BlokError::new(
            "monitor_invalid_json",
            format!("Invalid JSON from {url}: {e}"),
            "cli.monitor",
            ErrorCategory::Internal,
        )
    })
}

async fn get_text(
    client: &reqwest::Client,
    url: &str,
    token: Option<&str>,
) -> Result<String, BlokError> {
    let mut req = client.get(url);
    if let Some(tok) = token {
        req = req.bearer_auth(tok);
    }
    let resp = req.send().await.map_err(|e| {
        BlokError::new(
            "monitor_unreachable",
            format!("Could not reach {url}: {e}"),
            "cli.monitor",
            ErrorCategory::Dependency,
        )
    })?;
    if !resp.status().is_success() {
        return Err(BlokError::new(
            "monitor_http_error",
            format!("{url} returned HTTP {}", resp.status().as_u16()),
            "cli.monitor",
            ErrorCategory::Dependency,
        ));
    }
    resp.text().await.map_err(|e| {
        BlokError::unexpected(
            format!("Failed reading body from {url}: {e}"),
            "cli.monitor",
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_view_shows_readiness_and_only_the_watched_families() {
        let ready = json!({ "status": "not_ready", "checks": { "database": "ok", "workers": "nodejs: boot failed" } });
        let prom = "blok_durable_runs{workflow=\"pay\",status=\"waiting\"} 2\n\
                    blok_durable_runs_due{workflow=\"pay\"} 1\n\
                    blok_journal_up{service=\"gw\"} 1\n";
        let view = render_monitor_view(
            "http://x",
            &json!({ "status": "ok", "workflows": 3 }),
            None,
            None,
            None,
            Some(prom),
            Some(&ready),
        );
        assert!(view.contains("Ready: not_ready | database: ok | workers: nodejs: boot failed"));
        assert!(view.contains("blok_durable_runs{workflow=\"pay\",status=\"waiting\"} 2"));
        assert!(view.contains("blok_journal_up{"));
        assert!(!view.contains("blok_durable_runs_due{"));
    }
}
