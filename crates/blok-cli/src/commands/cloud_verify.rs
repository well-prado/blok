//! `blokctl cloud verify`: is this folder a BLOK app? BLOK Cloud deploys nothing else (ADR 0039).
//!
//! The same rules as the panel's `lib/blokapp.ts` (well-prado/blok-cloud): `blok.json` says
//! which BLOK 3 release the app is on (`"blok": "3.x.y"`, written by `init`, `new` and
//! `upgrade`), names the app, enables a BLOK runtime; the app serves at least one workflow; and
//! its own Dockerfile, when it has one, builds on the BLOK base image and starts `blokctl serve`.
//! `cloud deploy` runs it before uploading, and the panel's build runs it in the build itself.

use std::fmt::Write as _;
use std::path::Path;

use blok_domain::BlokError;
use serde::Serialize;
use serde_json::Value;

const NODE: &str = "cli.cloud.verify";
/// Bumped with the panel's `BLOK_APP_SPEC` when a rule is added.
pub const BLOK_APP_SPEC: u32 = 1;

/// The verdict on one folder.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Verdict {
    pub ok: bool,
    pub spec: u32,
    pub name: Option<String>,
    pub blok: Option<String>,
    pub workflows: usize,
    /// `generated` (none: `deploy init` writes it), `blok`, or `foreign`.
    pub dockerfile: &'static str,
    pub problems: Vec<String>,
}

/// The verdict on `dir`.
pub fn verify_app(dir: &Path) -> Verdict {
    let mut v = Verdict {
        ok: false,
        spec: BLOK_APP_SPEC,
        name: None,
        blok: None,
        workflows: 0,
        dockerfile: "generated",
        problems: Vec::new(),
    };
    let Some(config) = read_config(dir, &mut v) else {
        return v;
    };
    check_config(&config, &mut v);
    match config.get("services").and_then(Value::as_object) {
        Some(services) if !services.is_empty() => check_services(dir, services, &mut v),
        _ => count_workflows(dir, &dir.join("workflows"), &mut v),
    }
    if v.workflows == 0 && v.problems.iter().all(|p| !p.starts_with("service ")) {
        v.problems
            .push("no workflow under workflows/: a BLOK app serves at least one".to_owned());
    }
    if let Ok(text) = std::fs::read_to_string(dir.join("Dockerfile")) {
        check_dockerfile(&text, &mut v);
    }
    v.ok = v.problems.is_empty();
    v
}

fn read_config(dir: &Path, v: &mut Verdict) -> Option<serde_json::Map<String, Value>> {
    let Ok(text) = std::fs::read_to_string(dir.join("blok.json")) else {
        v.problems.push(
            "blok.json is missing: a BLOK app has one at its root (blokctl init writes it)"
                .to_owned(),
        );
        return None;
    };
    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&text) {
        return Some(map);
    }
    v.problems.push("blok.json is not a JSON object".to_owned());
    None
}

/// `3.x.y` or `3.x.y-pre`: a BLOK 3 release.
pub fn is_blok3_version(raw: &str) -> bool {
    let (core, pre) = match raw.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (raw, None),
    };
    let parts: Vec<&str> = core.split('.').collect();
    let numeric = |s: &&str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let pre_ok = pre
        .is_none_or(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.'));
    parts.len() == 3 && parts[0] == "3" && parts.iter().all(numeric) && pre_ok
}

fn check_config(config: &serde_json::Map<String, Value>, v: &mut Verdict) {
    v.name = config
        .get("name")
        .and_then(Value::as_str)
        .filter(|n| !n.trim().is_empty())
        .map(str::to_owned);
    if v.name.is_none() {
        v.problems.push("blok.json has no \"name\"".to_owned());
    }
    match config.get("blok") {
        Some(Value::String(s)) if is_blok3_version(s) => v.blok = Some(s.clone()),
        None => v.problems.push(
            "blok.json does not say it is a BLOK 3 app: add \"blok\": \"<version>\" (blokctl upgrade writes it)"
                .to_owned(),
        ),
        Some(other) => v.problems.push(format!(
            "blok.json \"blok\" is {other}, not a BLOK 3 release (3.x.y)"
        )),
    }
    let runtimes: Vec<Option<&str>> = match config.get("runtimes").and_then(|r| r.get("enabled")) {
        Some(Value::Object(m)) => m.keys().map(|k| Some(k.as_str())).collect(),
        Some(Value::Array(a)) => a.iter().map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    if runtimes.is_empty() {
        v.problems.push(
            "blok.json enables no runtime (\"runtimes\": { \"enabled\": { \"runtime.bun\": {} } })"
                .to_owned(),
        );
    } else if runtimes
        .iter()
        .any(|r| !r.is_some_and(|r| r.starts_with("runtime.")))
    {
        v.problems.push(
            "blok.json \"runtimes.enabled\" names something that is not a BLOK runtime (runtime.<name>)"
                .to_owned(),
        );
    }
}

/// A project of services (ADR 0038): each service is a BLOK app of its own, and all must be.
fn check_services(dir: &Path, services: &serde_json::Map<String, Value>, v: &mut Verdict) {
    for (name, spec) in services {
        let path = spec
            .get("path")
            .and_then(Value::as_str)
            .map_or("", |p| p.trim_start_matches("./").trim_end_matches('/'));
        if path.is_empty() || path.starts_with('/') || path.split('/').any(|s| s == "..") {
            v.problems
                .push(format!("service {name} has no \"path\" inside the project"));
            continue;
        }
        let inner = verify_app(&dir.join(path));
        v.workflows += inner.workflows;
        v.problems.extend(
            inner
                .problems
                .into_iter()
                .map(|p| format!("service {name}: {p}")),
        );
    }
}

/// Counts what `blokctl` loads as workflows: JSON with `steps` (and a `trigger` object, if any), or a code workflow.
fn count_workflows(root: &Path, dir: &Path, v: &mut Verdict) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        // A workflow's `<wf>.test.json` and `<wf>.eval.json` are never workflows.
        let of_test = crate::project::is_workflow_test_file(&path);
        if name.starts_with('.') || name == "node_modules" || of_test {
            continue;
        }
        if path.is_dir() {
            count_workflows(root, &path, v);
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        match path.extension().and_then(|e| e.to_str()) {
            Some("json") => count_json_workflow(path.strip_prefix(root).unwrap_or(&path), &text, v),
            Some("ts") if is_code_workflow_ts(&text) => v.workflows += 1,
            Some("rs") if text.contains("#[workflow") || text.contains("::workflow]") => {
                v.workflows += 1;
            }
            _ => {}
        }
    }
}

fn count_json_workflow(path: &Path, text: &str, v: &mut Verdict) {
    let wf = serde_json::from_str::<Value>(text).ok();
    // A workflow without a trigger runs as a step of another (ADR 0035).
    let ok = wf.as_ref().is_some_and(|wf| {
        wf.get("trigger").is_none_or(Value::is_object)
            && wf.get("steps").is_some_and(Value::is_array)
    });
    if ok {
        v.workflows += 1;
    } else {
        v.problems.push(format!(
            "{} is not a BLOK workflow (a JSON object with \"steps\")",
            path.display()
        ));
    }
}

fn is_code_workflow_ts(text: &str) -> bool {
    let squashed: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    squashed.contains("export default workflow(") || squashed.contains("export default workflow (")
}

/// An own Dockerfile is a BLOK image when it takes `ARG BLOKCTL_IMAGE`, builds a stage
/// `FROM ${BLOKCTL_IMAGE}`, and its last ENTRYPOINT runs `blokctl serve`, as `deploy init` writes it.
pub fn check_dockerfile(text: &str, v: &mut Verdict) {
    let joined = text.replace("\\\r\n", " ").replace("\\\n", " ");
    let lines: Vec<&str> = joined
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    let words = |l: &str| l.split_whitespace().map(str::to_owned).collect::<Vec<_>>();
    let arg = lines.iter().any(|l| {
        let w = words(l);
        w.len() == 2
            && w[0].eq_ignore_ascii_case("ARG")
            && (w[1] == "BLOKCTL_IMAGE" || w[1].starts_with("BLOKCTL_IMAGE="))
    });
    let from = lines.iter().any(|l| {
        let w: Vec<String> = words(l)
            .into_iter()
            .filter(|x| !x.starts_with("--platform="))
            .collect();
        w.len() >= 2
            && w[0].eq_ignore_ascii_case("FROM")
            && (w[1] == "${BLOKCTL_IMAGE}" || w[1] == "$BLOKCTL_IMAGE")
            && (w.len() == 2 || (w.len() == 4 && w[2].eq_ignore_ascii_case("AS")))
    });
    let serve = lines
        .iter()
        .rev()
        .find(|l| {
            l.get(..11)
                .is_some_and(|k| k.eq_ignore_ascii_case("ENTRYPOINT "))
        })
        .is_some_and(|l| l.get(11..).is_some_and(serves_blok));
    v.dockerfile = if arg && from && serve {
        "blok"
    } else {
        "foreign"
    };
    if !arg || !from {
        v.problems.push("the Dockerfile does not build on the BLOK base image (ARG BLOKCTL_IMAGE and FROM ${BLOKCTL_IMAGE}); delete it and BLOK Cloud generates one".to_owned());
    }
    if !serve {
        v.problems.push("the Dockerfile does not start the app with blokctl serve (ENTRYPOINT [\"blokctl\", \"serve\", ...])".to_owned());
    }
}

fn serves_blok(value: &str) -> bool {
    let Ok(Value::Array(argv)) = serde_json::from_str::<Value>(value.trim()) else {
        return false;
    };
    let program = argv.first().and_then(Value::as_str);
    matches!(program, Some("blokctl" | "/usr/local/bin/blokctl"))
        && argv.get(1).and_then(Value::as_str) == Some("serve")
}

/// The verdict on `dir`, and when its shape is a BLOK app, `blokctl check` too (BLOK-193): an app
/// that does not pass the check would only fail later, in the cloud build.
pub async fn verify_and_check(dir: &Path) -> Verdict {
    let mut v = verify_app(dir);
    if v.ok
        && let Err(err) = crate::commands::workflow::cmd_check(dir).await
    {
        let first = err
            .message
            .lines()
            .take(12)
            .collect::<Vec<_>>()
            .join("\n    ");
        v.problems
            .push(format!("blokctl check fails ({}): {first}", err.code));
        v.ok = false;
    }
    v
}

/// The error `cloud deploy` and `cloud verify` fail with.
pub fn not_a_blok_app(v: &Verdict) -> BlokError {
    BlokError::invalid_input(
        format!(
            "This folder is not a BLOK app, and BLOK Cloud deploys only BLOK apps:\n  - {}",
            v.problems.join("\n  - ")
        ),
        NODE,
    )
    .with_remediation(
        "Make it one with `blokctl init` (or `blokctl upgrade`, which records \"blok\" in blok.json), then `blokctl cloud verify`.",
    )
}

/// `blokctl cloud verify [--json]`: the verdict, failing (exit 1) when the folder is not a BLOK app.
pub async fn cmd_cloud_verify(dir: &Path, json: bool) -> Result<String, BlokError> {
    let v = verify_and_check(dir).await;
    if json {
        let text = serde_json::to_string_pretty(&v)
            .map_err(|e| BlokError::unexpected(e.to_string(), NODE))?;
        return if v.ok {
            Ok(format!("{text}\n"))
        } else {
            Err(BlokError::invalid_input(text, NODE))
        };
    }
    if !v.ok {
        return Err(not_a_blok_app(&v));
    }
    let mut out = String::new();
    let _ = writeln!(
        out,
        "BLOK app \"{}\" on BLOK {}: {} workflow(s), {} Dockerfile, blokctl check passes. BLOK Cloud can deploy it.",
        v.name.as_deref().unwrap_or(""),
        v.blok.as_deref().unwrap_or(""),
        v.workflows,
        v.dockerfile
    );
    Ok(out)
}

#[cfg(test)]
#[path = "cloud_verify/tests.rs"]
mod tests;
