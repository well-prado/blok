//! `.blok/runtime-profile.json`, written by every `blokctl check`: what the app needs from the
//! platform that runs it (BLOK Cloud picks on-demand, always-on or split from it). Version 1:
//! the triggers it uses, its shortest cron interval, queues, realtime, runtimes, pages and SSR,
//! and the synchronous http routes that call out (`http/request@1`, AI nodes) and may run long.

use std::collections::BTreeSet;
use std::path::Path;

use blok_domain::{Branch, Entry};
use chrono::{TimeZone, Utc};
use serde::Serialize;

use crate::project::{BlokProjectConfig, LoadedProject};

/// The profile's schema version; a change that removes or renames a field raises it.
pub const VERSION: u32 = 1;

/// Families whose nodes call a model: a route that waits on one can take many seconds.
const AI_FAMILIES: &[&str] = &[
    "ai",
    "anthropic",
    "openai",
    "llm",
    "gemini",
    "mistral",
    "groq",
    "cohere",
    "ollama",
];

/// Effects that stay in the app's own database.
const OWN_DATA_EFFECTS: &[&str] = &["db", "db.read", "db.touch", "kv", "kv.read"];

/// A record the platform reads, one flag per feature, not a state machine.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeProfile {
    pub version: u32,
    pub triggers: Triggers,
    /// The shortest gap between two runs of any cron, in seconds (none without crons).
    pub min_cron_interval_seconds: Option<i64>,
    pub queues: Vec<String>,
    /// The streams a `stream` trigger reads (CLOUD-8): their workers poll, like a queue's.
    pub streams: Vec<String>,
    /// The streams whose records a node brings from a broker (ADR 0061): the app must be running
    /// to hear one, so a platform must not let it sleep.
    pub stream_sources: Vec<String>,
    /// The streams whose source only asks its service every so often (BLOK-472): the app may sleep
    /// in between, and says in its wake hint when the next look is.
    pub polled_sources: Vec<String>,
    /// Some workflow waits for a signal or a timer (durable `wait`).
    pub waits: bool,
    /// The app publishes or subscribes to realtime channels (`/__blok/realtime`).
    pub realtime: bool,
    pub runtimes: Vec<String>,
    /// Some route renders an Inertia page.
    pub pages: bool,
    /// The page app renders on the server (`client/src/ssr.tsx`).
    pub ssr: bool,
    pub long_sync_routes: Vec<LongSyncRoute>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Triggers {
    pub http: usize,
    pub cron: usize,
    pub queue: usize,
    pub stream: usize,
    pub channel: usize,
    pub runs: usize,
    pub release: usize,
    pub mcp: usize,
}

/// A synchronous http route (no `wait`) that calls out and so may hold its request long.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LongSyncRoute {
    pub workflow: String,
    pub method: String,
    pub path: String,
    pub calls: Vec<String>,
    /// The trigger has a `stream` (ADR 0071): the caller already reads the answer while it is made.
    #[serde(skip)]
    pub in_pieces: bool,
}

impl Triggers {
    fn count(&mut self, trigger: &blok_domain::Trigger) {
        self.http += usize::from(trigger.http.is_some());
        self.cron += usize::from(trigger.cron.is_some());
        self.queue += usize::from(trigger.queue.is_some());
        self.stream += usize::from(trigger.stream.is_some());
        self.channel += usize::from(trigger.channel.is_some());
        self.runs += usize::from(trigger.runs.is_some());
        self.release += usize::from(trigger.release.is_some());
        self.mcp += usize::from(trigger.mcp.is_some());
    }
}

/// Builds the profile of a loaded project.
pub fn profile(project_dir: &Path, loaded: &LoadedProject) -> RuntimeProfile {
    let mut out = RuntimeProfile {
        version: VERSION,
        ..RuntimeProfile::default()
    };
    let mut queues = BTreeSet::new();
    let mut streams = BTreeSet::new();
    let mut sources = BTreeSet::new();
    let mut polled = BTreeSet::new();
    for (id, wf) in &loaded.workflows {
        let mut nodes = BTreeSet::new();
        let waits = walk(&wf.steps, &mut nodes);
        out.waits |= waits;
        out.pages |= wf.response.as_ref().is_some_and(|r| r.page.is_some());
        let Some(trigger) = &wf.trigger else {
            continue;
        };
        out.triggers.count(trigger);
        if let Some(cron) = &trigger.cron {
            let tz = cron.timezone.as_deref().unwrap_or("UTC");
            if let Some(gap) = min_interval(&cron.schedule, tz) {
                out.min_cron_interval_seconds =
                    Some(out.min_cron_interval_seconds.map_or(gap, |m| m.min(gap)));
            }
        }
        if let Some(queue) = &trigger.queue {
            queues.insert(queue.name.clone());
        }
        if let Some(stream) = &trigger.stream {
            streams.insert(stream.name.clone());
            if let Some(source) = &stream.source {
                let contract = loaded.contracts.get(&source.node);
                let polls = contract.is_some_and(blok_domain::NodeContract::is_polled_source);
                let of = if polls { &mut polled } else { &mut sources };
                of.insert(stream.name.clone());
            }
        }
        if let Some(http) = &trigger.http {
            let calls: Vec<String> = nodes.into_iter().filter(|n| calls_out(n, loaded)).collect();
            if !waits && !calls.is_empty() {
                out.long_sync_routes.push(LongSyncRoute {
                    workflow: id.clone(),
                    method: format!("{:?}", http.method).to_ascii_uppercase(),
                    path: http.path.clone(),
                    calls,
                    in_pieces: http.stream.is_some(),
                });
            }
        }
    }
    out.queues = queues.into_iter().collect();
    out.streams = streams.into_iter().collect();
    out.stream_sources = sources.into_iter().collect();
    out.polled_sources = polled.into_iter().collect();
    let project = BlokProjectConfig::load(project_dir).ok();
    let has_channel_rules = project
        .as_ref()
        .is_some_and(|p| !p.realtime.authorize.is_empty() || p.realtime.socketio.is_some());
    out.runtimes = project
        .map(|p| p.runtimes.enabled.into_keys().collect())
        .unwrap_or_default();
    out.ssr = project_dir.join("client/src/ssr.tsx").is_file();
    out.realtime = has_channel_rules || uses_realtime(project_dir);
    out
}

/// Writes `.blok/runtime-profile.json` and returns the warnings for the check's output.
pub(crate) fn write(
    project_dir: &Path,
    loaded: &LoadedProject,
) -> Result<Vec<(String, String)>, blok_domain::BlokError> {
    let profile = profile(project_dir, loaded);
    let text = serde_json::to_string_pretty(&profile).unwrap_or_default() + "\n";
    crate::inside::write(project_dir, ".blok/runtime-profile.json", &text)?;
    Ok(profile
        .long_sync_routes
        .iter()
        .filter(|r| !r.in_pieces)
        .map(|r| {
            let line = format!(
                "{} {} ({}) waits on {} inside the request: a slow answer holds it open and \
                 counts against the platform's request timeout. Send the answer in pieces \
                 (`stream` on the trigger), do the call from @blok/queue, or give the workflow a `wait`.",
                r.method,
                r.path,
                r.workflow,
                r.calls.join(", ")
            );
            (r.workflow.clone(), line)
        })
        .collect())
}

/// Crons that fire more often than once a minute and whose every run is journaled (BLOK-557): each
/// tick keeps a run, its steps and its spans until retention removes them.
pub(crate) fn busy_crons(loaded: &LoadedProject) -> Vec<(String, String)> {
    let native: Vec<_> = blok_engine::system_contracts();
    let mut contracts = loaded.contracts.clone();
    contracts.extend(native.iter().map(|c| (c.id.clone(), c.clone())));
    let native = native.into_iter().map(|c| c.id).collect();
    let often = |(id, wf): &(String, blok_domain::Workflow)| {
        let cron = wf.trigger.as_ref()?.cron.as_ref()?;
        let gap = min_interval(&cron.schedule, cron.timezone.as_deref().unwrap_or("UTC"))?;
        (gap < 60).then(|| (id.clone(), gap))
    };
    let mut found: Vec<_> = loaded.workflows.iter().filter_map(often).collect();
    if found.is_empty() {
        return Vec::new();
    }
    let journaled = blok_engine::journaled(&loaded.workflows, &contracts, &native);
    found.retain(|(id, _)| journaled.contains(id));
    let line = |(id, gap): (String, i64)| {
        let runs = 86_400 / gap.max(1);
        let line = format!(
            "{id} fires every {gap} s and each run is kept with its steps, up to {runs} a day, \
             because it changes more than one commit on the project database. Find the work in one \
             commit (one step, or one `transaction` block that queues a job with queue/enqueue@1), \
             or start it when there is some, with a `channel` trigger."
        );
        (id, line)
    };
    found.into_iter().map(line).collect()
}

/// Collects every node the entries name; true when one of them is a `wait`.
fn walk(entries: &[Entry], nodes: &mut BTreeSet<String>) -> bool {
    let mut waits = false;
    for entry in entries {
        waits |= match entry {
            Entry::Step(step) => {
                nodes.insert(step.node.clone());
                let on_error = step.on_error.as_deref().unwrap_or_default();
                walk(on_error, nodes)
            }
            Entry::Wait(_) => true,
            Entry::Parallel { parallel } => walk(parallel, nodes),
            Entry::Transaction(tx) => walk(&tx.steps, nodes),
            Entry::Conditions { conditions } => conditions.iter().fold(false, |w, branch| {
                let steps = match branch {
                    Branch::If { steps, .. } | Branch::Else { steps } => steps,
                };
                walk(steps, nodes) || w
            }),
            Entry::Fail(_) => false,
        };
    }
    waits
}

/// An AI family's name is only a guess: a node whose contract has no connection and no effect
/// beyond the app's own data answers from what it has (a list of models kept in the code).
fn calls_out(node: &str, loaded: &LoadedProject) -> bool {
    let family = node.split('/').next().unwrap_or_default();
    let stays_home = loaded.contracts.get(node).is_some_and(|contract| {
        contract.connections.is_empty()
            && contract
                .effects
                .iter()
                .all(|effect| OWN_DATA_EFFECTS.contains(&effect.as_str()))
    });
    node.starts_with("http/request@") || (AI_FAMILIES.contains(&family) && !stays_home)
}

/// The shortest gap between two of the next runs of a schedule, over the next 400 of them.
fn min_interval(schedule: &str, tz: &str) -> Option<i64> {
    let parsed = blok_domain::cron::parse_schedule(schedule).ok()?;
    let mut at = Utc.with_ymd_and_hms(2027, 1, 4, 0, 0, 0).single()?;
    let mut best: Option<i64> = None;
    for _ in 0..400 {
        let next = blok_domain::cron::next_run(&parsed, at, tz).ok()?;
        let gap = (next - at).num_seconds();
        if best.is_some() {
            best = Some(best.map_or(gap, |b| b.min(gap)));
        } else {
            best = Some(i64::MAX);
        }
        at = next;
    }
    best.filter(|b| *b != i64::MAX)
}

const REALTIME: &str = "__blok/realtime";

/// Whether the app's workflows, client or own files in `public/` name the realtime endpoints. What
/// the client's build put in `public/assets/` is not read: a library in it may only name them.
fn uses_realtime(project_dir: &Path) -> bool {
    let public = std::fs::read_dir(project_dir.join("public"));
    let served = public.into_iter().flatten().flatten().any(|entry| {
        let path = entry.path();
        if path.is_dir() {
            return entry.file_name() != "assets" && mentions(&path, REALTIME, 1);
        }
        std::fs::read_to_string(&path).is_ok_and(|text| text.contains(REALTIME))
    });
    let written = ["workflows", "client/src", "nodes"];
    served
        || written
            .iter()
            .any(|dir| mentions(&project_dir.join(dir), REALTIME, 0))
}

fn mentions(dir: &Path, needle: &str, depth: usize) -> bool {
    if depth > 8 {
        return false;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('.') || name == "node_modules" {
            return false;
        }
        if path.is_dir() {
            return mentions(&path, needle, depth + 1);
        }
        std::fs::read_to_string(&path).is_ok_and(|text| text.contains(needle))
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use serde_json::json;

    use super::{min_interval, profile};
    use crate::project::LoadedProject;

    fn wf(value: &serde_json::Value) -> blok_domain::Workflow {
        serde_json::from_value(value.clone()).unwrap()
    }

    #[test]
    fn cron_intervals_are_the_shortest_gap() {
        assert_eq!(min_interval("* * * * *", "UTC"), Some(60));
        assert_eq!(min_interval("*/15 * * * *", "UTC"), Some(900));
        assert_eq!(min_interval("0 9,17 * * *", "UTC"), Some(8 * 3600));
        assert_eq!(min_interval("not a cron", "UTC"), None);
    }

    #[test]
    fn http_only_minute_cron_and_long_routes_are_profiled() {
        let dir = std::env::temp_dir().join(format!("blok-profile-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("client/src")).unwrap();
        let mut loaded = LoadedProject::default();
        let only_http = profile(&dir, &loaded);
        assert_eq!(only_http.version, 1);
        assert_eq!(only_http.min_cron_interval_seconds, None);
        assert!(!only_http.realtime && !only_http.ssr);

        loaded.workflows = vec![
            (
                "workflows/fetch@1".to_owned(),
                wf(&json!({
                    "name": "Fetch", "trigger": { "http": { "method": "POST", "path": "/fetch" } },
                    "steps": [{ "name": "call", "node": "http/request@1", "inputs": {} },
                              { "name": "ask", "node": "openai/chat@1", "inputs": {} }]
                })),
            ),
            (
                "workflows/approve@1".to_owned(),
                wf(&json!({
                    "name": "Approve", "trigger": { "http": { "method": "POST", "path": "/approve" } },
                    "steps": [{ "name": "call", "node": "http/request@1", "inputs": {} },
                              { "name": "w", "wait": { "event": "ok", "timeout": "1h" } }]
                })),
            ),
            (
                "workflows/tick@1".to_owned(),
                wf(&json!({
                    "name": "Tick", "trigger": { "cron": { "schedule": "* * * * *" } }, "steps": []
                })),
            ),
            (
                "workflows/mail@1".to_owned(),
                wf(&json!({
                    "name": "Mail", "trigger": { "queue": { "name": "emails" } }, "steps": []
                })),
            ),
        ];
        std::fs::write(dir.join("client/src/ssr.tsx"), "export {}").unwrap();
        std::fs::write(
            dir.join("client/src/live.ts"),
            "new WebSocket('/__blok/realtime')",
        )
        .unwrap();
        let p = profile(&dir, &loaded);
        assert_eq!(
            (p.triggers.http, p.triggers.cron, p.triggers.queue),
            (2, 1, 1)
        );
        assert_eq!(p.min_cron_interval_seconds, Some(60));
        assert_eq!(p.queues, ["emails"]);
        assert!(p.waits && p.realtime && p.ssr);
        assert_eq!(
            p.long_sync_routes.len(),
            1,
            "the route with a wait is not synchronous"
        );
        assert_eq!(p.long_sync_routes[0].path, "/fetch");
        assert_eq!(
            p.long_sync_routes[0].calls,
            ["http/request@1", "openai/chat@1"]
        );
    }

    #[test]
    fn an_app_may_sleep_between_the_looks_of_a_source_that_polls() {
        let mut loaded = LoadedProject::default();
        for (name, output) in [
            (
                "feed",
                json!({ "properties": { "nextAt": { "type": "integer" } } }),
            ),
            ("broker", json!({ "properties": {} })),
        ] {
            let contract = json!({ "id": format!("t/{name}@1"), "runtime": "runtime.nodejs",
                "input": {}, "output": output, "effects": ["stream.source"] });
            let contract: blok_domain::NodeContract = serde_json::from_value(contract).unwrap();
            loaded.contracts.insert(contract.id.clone(), contract);
            let trigger = json!({ "stream": { "name": name, "group": "g",
                "source": { "node": format!("t/{name}@1") } } });
            let workflow = wf(&json!({ "name": name, "trigger": trigger, "steps": [] }));
            loaded
                .workflows
                .push((format!("workflows/{name}@1"), workflow));
        }
        let p = profile(&std::env::temp_dir().join("blok-profile-none"), &loaded);
        assert_eq!(
            (p.stream_sources, p.polled_sources),
            (vec!["broker".to_owned()], vec!["feed".to_owned()])
        );
    }

    #[test]
    fn a_route_that_answers_in_pieces_is_long_but_not_warned_about() {
        let dir = std::env::temp_dir().join(format!("blok-profile-pieces-{}", std::process::id()));
        let route = |path: &str, stream: serde_json::Value| {
            let mut http = json!({ "method": "POST", "path": path });
            http.as_object_mut()
                .unwrap()
                .extend(stream.as_object().unwrap().clone());
            wf(&json!({
                "name": "Ask", "trigger": { "http": http },
                "steps": [{ "name": "ask", "node": "openai/chat@1", "inputs": {} }]
            }))
        };
        let workflows = vec![
            ("workflows/whole@1".to_owned(), route("/whole", json!({}))),
            (
                "workflows/pieces@1".to_owned(),
                route("/pieces", json!({ "stream": { "as": "sse" } })),
            ),
        ];
        let loaded = LoadedProject {
            workflows,
            ..LoadedProject::default()
        };
        assert_eq!(profile(&dir, &loaded).long_sync_routes.len(), 2);
        let warnings = super::write(&dir, &loaded).unwrap();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].1.contains("/whole"));
    }

    /// BLOK-557: only a cron that both fires often and stores every run is named.
    #[test]
    fn a_cron_under_a_minute_is_warned_about_when_each_run_is_kept() {
        let write =
            |name: &str| json!({ "name": name, "node": "db/write@1", "inputs": { "query": "q" } });
        let cron = |schedule: &str, steps: serde_json::Value| {
            let trigger = json!({ "cron": { "schedule": schedule } });
            wf(&json!({ "name": "Sweep", "trigger": trigger, "steps": steps }))
        };
        let two = json!([write("a"), write("b")]);
        let block = json!([{ "transaction": "both", "steps": two }]);
        let workflows = [
            ("one", cron("* * * * * *", json!([write("a")]))),
            ("block", cron("*/5 * * * * *", block)),
            ("two", cron("*/5 * * * * *", two.clone())),
            ("minute", cron("* * * * *", two)),
        ];
        let id = |(name, wf): (&str, _)| (format!("workflows/{name}@1"), wf);
        let loaded = LoadedProject {
            workflows: workflows.into_iter().map(id).collect(),
            ..LoadedProject::default()
        };
        let found = super::busy_crons(&loaded);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].0, "workflows/two@1");
        assert!(found[0].1.contains("every 5 s") && found[0].1.contains("17280 a day"));
    }

    #[test]
    fn an_ai_node_that_stays_home_does_not_hold_the_route() {
        let contract = |id: &str, more: serde_json::Value| -> blok_domain::NodeContract {
            let mut value = json!({
                "id": id, "runtime": "runtime.nodejs", "input": {}, "output": {}
            });
            let extra = more.as_object().unwrap().clone();
            value.as_object_mut().unwrap().extend(extra);
            serde_json::from_value(value).unwrap()
        };
        let mut loaded = LoadedProject::default();
        for (id, more) in [
            ("llm/list-models@1", json!({})),
            ("llm/history@1", json!({ "effects": ["db.read"] })),
            ("llm/ask@1", json!({ "effects": ["network.read"] })),
            (
                "openai/embed@1",
                json!({ "connections": { "openai": { "provider": "openai" } } }),
            ),
        ] {
            loaded.contracts.insert(id.to_owned(), contract(id, more));
        }
        let steps: Vec<_> = [
            "llm/list-models@1",
            "llm/history@1",
            "llm/ask@1",
            "openai/embed@1",
            "groq/chat@1",
        ]
        .iter()
        .enumerate()
        .map(|(i, node)| json!({ "name": format!("s{i}"), "node": node, "inputs": {} }))
        .collect();
        loaded.workflows = vec![(
            "workflows/models@1".to_owned(),
            wf(&json!({
                "name": "Models", "trigger": { "http": { "method": "GET", "path": "/models" } },
                "steps": steps
            })),
        )];
        let p = profile(&std::env::temp_dir().join("blok-profile-none"), &loaded);
        assert_eq!(
            p.long_sync_routes[0].calls,
            ["groq/chat@1", "llm/ask@1", "openai/embed@1"],
            "a node with no contract at hand is still taken by its name"
        );
    }
}
