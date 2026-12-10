//! `blokctl monitor` — real-time terminal monitor connecting to a running Blok 3 server
//! (`/__blok/health`, `/__blok/metrics`, `/__blok/runs`, `/metrics`).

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

    Ok(render_monitor_view(
        base,
        &health,
        studio_health.as_ref(),
        metrics.as_ref(),
        runs.as_ref(),
        prom_text.as_deref(),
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

    if let Some(m) = metrics {
        let total = m["totalRuns"].as_u64().unwrap_or(0);
        let ok = m["succeeded"].as_u64().unwrap_or(0);
        let fail = m["failed"].as_u64().unwrap_or(0);
        let avg = m["avgDurationMs"].as_f64().unwrap_or(0.0);
        #[allow(clippy::cast_precision_loss)]
        let rate = if total > 0 {
            (ok as f64 / total as f64) * 100.0
        } else {
            100.0
        };
        let _ = writeln!(
            &mut out,
            "Runs: {total} total ({ok} ok / {fail} failed, {rate:.1}% success) | Avg latency: {avg:.2} ms"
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
            .filter(|l| {
                l.starts_with("blok_workflow_runs_total") || l.starts_with("blok_node_errors_total")
            })
            .take(6)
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

fn append_recent_runs(out: &mut String, list: &[Value]) {
    out.push_str("\nRecent Runs:\n");
    if list.is_empty() {
        out.push_str("  (no runs recorded yet)\n");
        return;
    }
    for r in list.iter().take(10) {
        let id = r["runId"].as_str().unwrap_or("-");
        let wf = r["workflowId"].as_str().unwrap_or("-");
        let st = if r["ok"].as_bool().unwrap_or(false) {
            "OK  "
        } else {
            "FAIL"
        };
        let ms = r["durationMs"].as_f64().unwrap_or(0.0);
        let err = r["errorCode"].as_str().unwrap_or("");
        let _ = writeln!(out, "  [{st}] {id:<24} {wf:<28} {ms:>7.2}ms  {err}");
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
