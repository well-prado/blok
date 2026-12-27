//! `blokctl cloud domains`: a project's own domains on BLOK Cloud, like `vercel domains`.
//!
//! The panel does the work (`/v1/projects/:id/domains`): `add` answers the DNS records to create
//! (a CNAME to the app, or an A record for a root domain whose DNS is not at Cloudflare, and a TXT
//! that proves the domain is yours), the panel then checks them by itself every few minutes,
//! issues a free certificate and serves it. `verify` checks at once (`--wait` follows it until the
//! domain is live). The plan does not matter; the service has to be public.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use blok_domain::BlokError;
use serde_json::{Value, json};

use super::cloud_api::{Api, project_id};

/// How long `verify --wait` follows a domain (a certificate takes up to 20 minutes).
const VERIFY_TIMEOUT: Duration = Duration::from_mins(25);

/// The table of the project's domains, with the records of those not live yet.
pub async fn cmd_domains_list(app: &str) -> Result<String, BlokError> {
    let mut api = Api::signed_in().await?;
    let id = project_id(&mut api, app).await?;
    let list = domains(&mut api, &id).await?;
    let items = list["domains"].as_array().cloned().unwrap_or_default();
    if items.is_empty() {
        return Ok(format!(
            "{app} has no custom domains.\nAdd one, on any plan: blokctl cloud domains add www.example.com\n"
        ));
    }
    let mut out = String::new();
    for d in &items {
        out.push_str(&describe(d));
    }
    Ok(out)
}

/// Adds the host and prints the records to create.
pub async fn cmd_domains_add(app: &str, host: &str) -> Result<String, BlokError> {
    let mut api = Api::signed_in().await?;
    let id = project_id(&mut api, app).await?;
    let d = api
        .post(
            &format!("/v1/projects/{id}/domains"),
            &json!({ "host": host }),
            "add the domain",
        )
        .await?;
    let mut out = describe(&d);
    let host = d["host"].as_str().unwrap_or(host);
    if let Some(to) = d["redirect_to"].as_str() {
        let _ = writeln!(
            out,
            "\n{to} needs its records too: blokctl cloud domains ls"
        );
    }
    let _ = writeln!(
        out,
        "\nCreate the records at your DNS provider. BLOK Cloud checks them every 5 minutes and\n\
         issues the HTTPS certificate by itself; to check now: blokctl cloud domains verify {host} --wait"
    );
    Ok(out)
}

/// Checks the records now; with `wait`, follows the domain until it is live or needs a fix.
pub async fn cmd_domains_verify(app: &str, host: &str, wait: bool) -> Result<String, BlokError> {
    let mut api = Api::signed_in().await?;
    let id = project_id(&mut api, app).await?;
    let host = host.trim().to_ascii_lowercase();
    let d = api
        .post(
            &format!("/v1/projects/{id}/domains/{host}/verify"),
            &json!({}),
            "verify the domain",
        )
        .await?;
    if !wait {
        return Ok(describe(&d));
    }
    let deadline = Instant::now() + VERIFY_TIMEOUT;
    let mut seen = String::new();
    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_secs(5)).await;
        let list = domains(&mut api, &id).await?;
        let Some(now) = find(&list, &host) else {
            return Err(super::cloud_api::cloud_error(format!("{host} was removed")));
        };
        let status = now["status"].as_str().unwrap_or("").to_owned();
        if status != seen {
            eprintln!("blok cloud: {host}: {}", status_text(&status));
            seen.clone_from(&status);
        }
        if !matches!(status.as_str(), "verifying" | "issuing") {
            return finish(&now, &status);
        }
    }
    Err(super::cloud_api::cloud_error(format!(
        "{host} is still {seen} after 25 minutes"
    )))
}

/// Removes the host from the app and deletes its certificate.
pub async fn cmd_domains_remove(app: &str, host: &str) -> Result<String, BlokError> {
    let mut api = Api::signed_in().await?;
    let id = project_id(&mut api, app).await?;
    let host = host.trim().to_ascii_lowercase();
    api.delete(
        &format!("/v1/projects/{id}/domains/{host}"),
        "remove the domain",
    )
    .await?;
    Ok(format!("Removed {host} from {app}.\n"))
}

async fn domains(api: &mut Api, id: &str) -> Result<Value, BlokError> {
    api.get(&format!("/v1/projects/{id}/domains"), "list the domains")
        .await
}

fn find(list: &Value, host: &str) -> Option<Value> {
    list["domains"]
        .as_array()?
        .iter()
        .find(|d| d["host"].as_str() == Some(host))
        .cloned()
}

/// `verify --wait`'s last word: live, or what is still wrong.
fn finish(d: &Value, status: &str) -> Result<String, BlokError> {
    let host = d["host"].as_str().unwrap_or_default();
    match status {
        "active" => Ok(format!("{host} is live: https://{host}\n")),
        _ => Err(super::cloud_api::cloud_error(format!(
            "{host}: {}{}",
            status_text(status),
            d["error"]
                .as_str()
                .map(|e| format!(": {e}"))
                .unwrap_or_default()
        ))
        .with_remediation(format!(
            "fix the records below, then run `blokctl cloud domains verify {host} --wait` again\n{}",
            records(d)
        ))),
    }
}

fn status_text(status: &str) -> &'static str {
    match status {
        "pending_dns" => "waiting for the DNS records",
        "verifying" => "checking the DNS records",
        "issuing" => "issuing the HTTPS certificate",
        "active" => "live with HTTPS",
        "failed" => "failed",
        _ => "unknown",
    }
}

/// One domain: its status line, then its records while it is not live.
pub fn describe(d: &Value) -> String {
    let host = d["host"].as_str().unwrap_or_default();
    let status = d["status"].as_str().unwrap_or_default();
    let mut out = format!("{host}  {}", status_text(status));
    if let Some(error) = d["error"].as_str().filter(|e| !e.is_empty()) {
        let _ = write!(out, ": {error}");
    }
    if let Some(to) = d["redirect_to"].as_str() {
        let _ = write!(out, " (sends visitors to {to})");
    }
    out.push('\n');
    if status != "active" {
        out.push_str(&records(d));
    }
    out
}

/// The records to create: `records` from the panel, else (older panels) its cname and txt.
fn records(d: &Value) -> String {
    let rows: Vec<(String, String, String)> = match d["records"].as_array() {
        Some(list) => list
            .iter()
            .map(|r| (field(r, "type"), field(r, "name"), field(r, "value")))
            .collect(),
        None => vec![
            (
                "CNAME".into(),
                field(&d["cname"], "name"),
                field(&d["cname"], "value"),
            ),
            (
                "TXT".into(),
                field(&d["txt"], "name"),
                field(&d["txt"], "value"),
            ),
        ],
    };
    let width = rows.iter().map(|r| r.1.len()).max().unwrap_or(0);
    let mut out = String::new();
    for (kind, name, value) in rows {
        let _ = writeln!(out, "  {kind:<5}  {name:<width$}  {value}");
    }
    out
}

fn field(v: &Value, key: &str) -> String {
    v[key].as_str().unwrap_or_default().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_an_apex_with_its_a_record_and_hides_records_once_live() {
        let d = json!({
            "host": "example.com", "status": "pending_dns", "error": "TXT asuid.example.com is missing",
            "records": [
                { "type": "A", "name": "example.com", "value": "20.1.2.3" },
                { "type": "TXT", "name": "asuid.example.com", "value": "F2AB" }
            ]
        });
        let text = describe(&d);
        assert!(text.starts_with(
            "example.com  waiting for the DNS records: TXT asuid.example.com is missing\n"
        ));
        assert!(text.contains("  A      example.com        20.1.2.3\n"));
        assert!(text.contains("  TXT    asuid.example.com  F2AB\n"));
        let live = json!({ "host": "example.com", "status": "active", "records": d["records"] });
        assert_eq!(describe(&live), "example.com  live with HTTPS\n");
    }

    #[test]
    fn a_root_that_redirects_says_where() {
        let d = json!({
            "host": "example.com", "status": "active", "redirect_to": "www.example.com"
        });
        assert_eq!(
            describe(&d),
            "example.com  live with HTTPS (sends visitors to www.example.com)\n"
        );
    }

    #[test]
    fn older_panels_without_records_show_cname_and_txt() {
        let d = json!({
            "host": "app.example.com", "status": "pending_dns",
            "cname": { "name": "app.example.com", "value": "ca-app.x.io" },
            "txt": { "name": "asuid.app.example.com", "value": "F2" }
        });
        assert!(describe(&d).contains("  CNAME  app.example.com        ca-app.x.io\n"));
    }

    #[test]
    fn a_failed_wait_names_the_records_to_fix() {
        let d =
            json!({ "host": "a.example.com", "status": "failed", "error": "boom", "records": [] });
        let err = finish(&d, "failed")
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("a.example.com: failed: boom"), "{err}");
    }
}
