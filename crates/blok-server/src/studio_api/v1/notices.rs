//! `GET /__blok/api/v1/notices`: what needs a look now, and which of it the caller has read
//! (BLOK-440). A notice is made from what is true at the moment, never stored, so it is gone when
//! its problem is; only that a person read it is kept. Its id says the occurrence: the same
//! trouble coming back is a new notice.

use std::collections::BTreeSet;
use std::hash::{DefaultHasher, Hash, Hasher};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use blok_alerting::{AlertState, AlertStore, alert_views};
use blok_domain::{BlokError, Principal};
use blok_engine::streams_move::list_spanning;
use blok_engine::{MetadataRecord, RunSearch, RunState, StudioMetadataStore};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::connection_state::rows;
use super::schedules;
use crate::studio_api::StudioState;
use crate::studio_api::files::NotReloaded;

/// Stuck runs, dead letters and releases looked at.
const LOOK: u32 = 200;
/// How long a new release is news.
const NEWS_MS: u64 = 7 * 86_400_000;
/// A read mark of a notice nobody has any more is kept this long.
const KEEP_MS: u64 = 30 * 86_400_000;
/// Read marks: one record a person and notice, so two tabs never undo each other.
const READ: &str = "studio-read-notices";
/// Who reads under `blokctl dev`, which asks nobody to sign in.
const LOCAL: &str = "local";

type Reply = (StatusCode, Json<Value>);

pub(super) fn router() -> Router<StudioState> {
    Router::new()
        .route("/__blok/api/v1/notices", get(list))
        .route("/__blok/api/v1/notices/read", post(read))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
enum Level {
    /// Something stopped working.
    Problem,
    /// It will, unless somebody acts.
    Warning,
    News,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Notice {
    id: String,
    kind: &'static str,
    level: Level,
    title: String,
    /// Since when, where it is known.
    #[serde(skip_serializing_if = "Option::is_none")]
    at_ms: Option<u64>,
    /// How many of the same it stands for.
    count: usize,
    /// What to open: one of `run`, `workflow`, `connection`, `queue`, `stream`, `schedule`,
    /// `alert`, `edge`, `release`, `file`, `client` or `blok`.
    to: Value,
}

async fn list(State(state): State<StudioState>, principal: Option<Extension<Principal>>) -> Reply {
    let (mut notices, failed) = current(&state).await;
    let marks = match &state.metadata_store {
        Some(store) => store.list(&of_person(principal.as_deref())).await,
        None => Ok(Vec::new()),
    };
    let marks = match marks {
        Ok(marks) => marks,
        Err(err) => return failure(&err),
    };
    let seen: BTreeSet<&str> = marks.iter().map(|mark| mark.key.as_str()).collect();
    notices.sort_by_key(|n| (n.level, std::cmp::Reverse(n.at_ms)));
    let rows: Vec<Value> = notices
        .iter()
        .map(|notice| {
            let mut row = json!(notice);
            row["read"] = json!(seen.contains(notice.id.as_str()));
            row
        })
        .collect();
    let unread = rows.iter().filter(|row| row["read"] == false).count();
    let body = json!({ "notices": rows, "unread": unread, "failed": failed });
    (StatusCode::OK, Json(body))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadBody {
    /// The notices; every one there is now when absent.
    ids: Option<Vec<String>>,
    /// `false` makes them unread again.
    #[serde(default = "yes")]
    read: bool,
}

const fn yes() -> bool {
    true
}

async fn read(
    State(state): State<StudioState>,
    principal: Option<Extension<Principal>>,
    body: Bytes,
) -> Reply {
    let text: &[u8] = if body.is_empty() { b"{}" } else { &body };
    let Ok(asked) = serde_json::from_slice::<ReadBody>(text) else {
        let message =
            "Send {\"ids\": [\"..\"]}, or nothing for all; \"read\": false takes it back.";
        let body = json!({ "error": "invalid_request", "message": message });
        return (StatusCode::BAD_REQUEST, Json(body));
    };
    let Some(store) = &state.metadata_store else {
        let message = "This server has no database to keep what was read.";
        let body = json!({ "error": "metadata_store_not_configured", "message": message });
        return (StatusCode::NOT_IMPLEMENTED, Json(body));
    };
    let now = state.clock.now_ms();
    let (notices, _) = current(&state).await;
    let ids: BTreeSet<String> = notices.into_iter().map(|notice| notice.id).collect();
    // One that ended meanwhile, or never was, leaves no mark.
    let chosen: Vec<&String> = match &asked.ids {
        Some(some) => some.iter().filter(|id| ids.contains(*id)).collect(),
        None => ids.iter().collect(),
    };
    let person = of_person(principal.as_deref());
    let done = mark(store.as_ref(), &person, &chosen, (asked.read, now)).await;
    let swept = match done {
        Ok(()) => sweep(store.as_ref(), &person, &ids, now).await,
        Err(err) => Err(err),
    };
    match swept {
        Ok(()) => (StatusCode::OK, Json(json!({ "marked": chosen.len() }))),
        Err(err) => failure(&err),
    }
}

async fn mark(
    store: &dyn StudioMetadataStore,
    person: &str,
    ids: &[&String],
    (read, now): (bool, u64),
) -> Result<(), BlokError> {
    for id in ids {
        if !read {
            store.delete(person, id).await?;
            continue;
        }
        let mark = MetadataRecord {
            namespace: person.to_owned(),
            key: (*id).clone(),
            value: json!({}),
            updated_at_ms: now,
        };
        store.put(&mark).await?;
    }
    Ok(())
}

/// Forgets the marks of notices that ended long ago. A source that did not answer now may still
/// have its notice, hence the wait.
async fn sweep(
    store: &dyn StudioMetadataStore,
    person: &str,
    current: &BTreeSet<String>,
    now: u64,
) -> Result<(), BlokError> {
    for mark in store.list(person).await? {
        if !current.contains(&mark.key) && mark.updated_at_ms + KEEP_MS < now {
            store.delete(person, &mark.key).await?;
        }
    }
    Ok(())
}

fn of_person(principal: Option<&Principal>) -> String {
    let who = principal.map_or(LOCAL, |who| who.subject.as_str());
    format!("{READ}:{who}")
}

fn failure(err: &BlokError) -> Reply {
    let body = json!({ "error": err.code, "message": err.message });
    (StatusCode::INTERNAL_SERVER_ERROR, Json(body))
}

/// Every notice there is, and what could not be looked at: an empty list must not say that all
/// is well when nobody could tell.
async fn current(state: &StudioState) -> (Vec<Notice>, Vec<Value>) {
    let looks = [
        ("runs", stuck(state).await),
        ("connections", connections(state).await),
        ("queues", queues(state).await),
        ("streams", streams(state).await),
        ("schedules", late(state).await),
        ("alerts", alerts(state).await),
        ("releases", releases(state).await),
    ];
    let mut notices = not_reloaded(state);
    notices.extend(certificates(state).await);
    notices.extend(client_off(state));
    notices.extend(newer(state).await);
    let mut failed = Vec::new();
    for (of, looked) in looks {
        match looked {
            Ok(found) => notices.extend(found),
            Err(err) => failed.push(json!({ "of": of, "error": err.code })),
        }
    }
    (notices, failed)
}

/// An edit `blokctl dev` could not take. The same error saved again is the same notice.
fn not_reloaded(state: &StudioState) -> Vec<Notice> {
    let troubles = state.files.as_ref().map(|files| files.not_reloaded());
    let notice = |trouble: NotReloaded| {
        let file = trouble.file.as_deref().unwrap_or("The last edit");
        let mut same = DefaultHasher::new();
        trouble.message.hash(&mut same);
        let mut to = json!({ "message": trouble.message });
        if let Some(file) = &trouble.file {
            to["file"] = json!(file);
        }
        if let Some(line) = trouble.line {
            to["line"] = json!(line);
        }
        Notice {
            id: format!("not_reloaded:{file}:{:x}", same.finish()),
            kind: "not_reloaded",
            level: Level::Problem,
            title: format!("{file} did not reload: what ran before it still runs."),
            at_ms: Some(trouble.at_ms),
            count: 1,
            to,
        }
    };
    troubles.into_iter().flatten().map(notice).collect()
}

/// The project's pages have nobody to build them (`blokctl dev`).
fn client_off(state: &StudioState) -> Option<Notice> {
    let why = state.files.as_ref()?.client_off()?;
    Some(Notice {
        id: "client_off".into(),
        kind: "client_off",
        level: Level::Warning,
        title: format!("The app's pages are off: {why}"),
        at_ms: None,
        count: 1,
        to: json!({ "client": "client/", "message": why }),
    })
}

type Found = Result<Vec<Notice>, BlokError>;

/// One a workflow. Its id is the newest stuck run's, so one more is a new notice.
async fn stuck(state: &StudioState) -> Found {
    let Some(store) = &state.trace_store else {
        return Ok(Vec::new());
    };
    let search = RunSearch {
        states: vec![RunState::Stuck],
        limit: LOOK,
        now_ms: state.clock.now_ms(),
        ..RunSearch::default()
    };
    let mut notices: Vec<Notice> = Vec::new();
    // Newest first.
    for run in store.search_runs(&search).await?.runs {
        let same = notices
            .iter_mut()
            .find(|n| n.to["workflow"] == run.workflow);
        if let Some(same) = same {
            same.count += 1;
            continue;
        }
        notices.push(Notice {
            id: format!("run_stuck:{}", run.id),
            kind: "run_stuck",
            level: Level::Problem,
            title: format!("A run of {} is stuck: an undo failed.", run.workflow),
            at_ms: Some(run.started_at_ms),
            count: 1,
            to: json!({ "run": run.id, "workflow": run.workflow }),
        });
    }
    Ok(notices)
}

async fn connections(state: &StudioState) -> Found {
    let Some(panel) = &state.connections else {
        return Ok(Vec::new());
    };
    let rows = rows(state, panel.as_ref()).await?;
    Ok(rows.iter().filter_map(connection).collect())
}

fn connection(row: &Value) -> Option<Notice> {
    let name = row["name"].as_str()?;
    let (level, what) = match row["state"].as_str()? {
        "missing" => (Level::Problem, "has no value yet"),
        "not_connected" => (Level::Problem, "is not connected"),
        "refused" => (Level::Problem, "was refused by its service"),
        "reconnect" => (Level::Problem, "must be connected again"),
        "expired" => (Level::Problem, "expired"),
        "failing" => (Level::Warning, "could not be renewed; BLOK tries again"),
        "expiring" => (Level::Warning, "expires soon"),
        _ => return None,
    };
    // One that no workflow uses stops nothing.
    let used = row["usedBy"].as_array().map_or(0, Vec::len);
    if used == 0 {
        return None;
    }
    let since = row["stateSinceAtMs"].as_u64();
    let state = row["state"].as_str()?;
    Some(Notice {
        id: format!("connection:{name}:{state}:{}", since.unwrap_or_default()),
        kind: "connection",
        level,
        title: format!("The connection {name} {what}."),
        at_ms: since,
        count: 1,
        to: json!({ "connection": name }),
    })
}

async fn queues(state: &StudioState) -> Found {
    let Some(store) = &state.dispatch_store else {
        return Ok(Vec::new());
    };
    let mut notices = Vec::new();
    for queue in store.queue_stats(state.clock.now_ms()).await? {
        if queue.dead == 0 {
            continue;
        }
        let newest = store.dead_letters(Some(&queue.queue), 1).await?;
        let Some(newest) = newest.first() else {
            continue;
        };
        notices.push(Notice {
            id: format!("queue_dead:{}:{}", queue.queue, newest.item.id),
            kind: "queue_dead",
            level: Level::Problem,
            title: format!("The queue {} has {} dead.", queue.queue, queue.dead),
            at_ms: Some(newest.dead_at_ms),
            count: usize::try_from(queue.dead).unwrap_or(usize::MAX),
            to: json!({ "queue": queue.queue }),
        });
    }
    Ok(notices)
}

/// A partition whose record keeps failing: the ones after it wait.
async fn streams(state: &StudioState) -> Found {
    let Some(found) = &state.streams else {
        return Ok(Vec::new());
    };
    let tier = (found.tier)();
    let mut notices = Vec::new();
    for stream in list_spanning(found.db.as_ref(), tier.as_deref()).await? {
        for part in stream.groups.iter().filter(|p| p.last_error.is_some()) {
            let (name, group, at) = (&stream.name, &part.group, part.next_offset);
            notices.push(Notice {
                id: format!("stream_failing:{name}:{group}:{}:{at}", part.partition),
                kind: "stream_failing",
                level: Level::Problem,
                title: format!("The group {group} is held at a record of {name} that fails."),
                at_ms: None,
                count: 1,
                to: json!({ "stream": name, "group": group, "partition": part.partition }),
            });
        }
    }
    Ok(notices)
}

/// A time that passed with no worker to start it.
async fn late(state: &StudioState) -> Found {
    let rows = schedules::rows(state, 1).await?;
    let late = rows.iter().filter_map(|row| {
        let at = row["late"]["unixMs"].as_u64()?;
        let workflow = row["workflow"].as_str()?;
        Some(Notice {
            // Not its time: each one missed would be a new notice.
            id: format!("schedule_late:{workflow}"),
            kind: "schedule_late",
            level: Level::Problem,
            title: format!("{workflow} should have started: is a worker running?"),
            at_ms: Some(at),
            count: 1,
            to: json!({ "schedule": workflow, "workflow": workflow }),
        })
    });
    Ok(late.collect())
}

async fn alerts(state: &StudioState) -> Found {
    let Some(store) = &state.observability.alerts else {
        return Ok(Vec::new());
    };
    let store: &dyn AlertStore = store.as_ref();
    let (alerts, silences) = (store.load_alerts().await?, store.list_silences().await?);
    let now = i64::try_from(state.clock.now_ms()).unwrap_or(i64::MAX);
    let views = alert_views(&alerts, now, &silences);
    // A silenced one was silenced so as not to be told.
    let firing = views
        .iter()
        .filter(|view| view.alert.state == AlertState::Firing && view.silenced_by.is_empty());
    let notice = |alert: &blok_alerting::Alert| {
        let since = alert.fired_at.unwrap_or(alert.active_at);
        let summary = alert.annotations.get("summary").map(ToString::to_string);
        Notice {
            id: format!("alert:{}:{}:{since}", alert.rule, alert.fingerprint),
            kind: "alert",
            level: Level::Problem,
            title: summary.unwrap_or_else(|| alert.rule.clone()),
            at_ms: u64::try_from(since).ok(),
            count: 1,
            to: json!({ "alert": alert.rule, "fingerprint": alert.fingerprint }),
        }
    };
    Ok(firing.map(|view| notice(&view.alert)).collect())
}

/// The newest release for a week; the first one is no news.
async fn releases(state: &StudioState) -> Found {
    let Some(releases) = &state.releases else {
        return Ok(Vec::new());
    };
    let now = state.clock.now_ms();
    let last = releases.list(i64::MAX, 1).await?;
    let last = last.into_iter().filter(|release| release.number > 1);
    let news = last.filter_map(|release| {
        let at = u64::try_from(release.at_ms).ok()?;
        (at + NEWS_MS > now).then(|| Notice {
            id: format!("release:{}", release.number),
            kind: "release",
            level: Level::News,
            title: match &release.about.by {
                Some(by) => format!("{by} published version {}.", release.number),
                None => format!("Version {} was published.", release.number),
            },
            at_ms: Some(at),
            count: 1,
            to: json!({ "release": release.number }),
        })
    });
    Ok(news.collect())
}

/// The edge renews what it issued itself long before; a file somebody gave is theirs to renew.
async fn certificates(state: &StudioState) -> Vec<Notice> {
    let Some(edge) = &state.edge else {
        return Vec::new();
    };
    let status = edge.status().await;
    let certificates = status["certificates"].as_array();
    let ends = certificates.into_iter().flatten();
    let soon = ends.filter(|certificate| certificate["expiresSoon"] == true);
    soon.map(|certificate| {
        let hosts = certificate["hosts"].as_array().into_iter().flatten();
        let hosts: Vec<&str> = hosts.filter_map(Value::as_str).collect();
        let days = certificate["daysLeft"].as_i64().unwrap_or_default();
        let (hosts, ended) = (hosts.join(", "), days < 0);
        let until = certificate["notAfter"].as_str().unwrap_or_default();
        Notice {
            id: format!("certificate:{hosts}:{until}"),
            kind: "certificate",
            level: if ended {
                Level::Problem
            } else {
                Level::Warning
            },
            title: if ended {
                format!("The certificate of {hosts} expired.")
            } else {
                format!("The certificate of {hosts} expires in {days} days.")
            },
            at_ms: None,
            count: 1,
            to: json!({ "edge": hosts }),
        }
    })
    .collect()
}

async fn newer(state: &StudioState) -> Option<Notice> {
    let shelf = std::sync::Arc::clone(state.shelf.as_ref()?);
    let look = tokio::task::spawn_blocking(move || shelf.newer_blok());
    let version = look.await.ok()??;
    Some(Notice {
        id: format!("blok:{version}"),
        kind: "blok",
        level: Level::News,
        title: format!("BLOK {version} is out."),
        at_ms: None,
        count: 1,
        to: json!({ "blok": version }),
    })
}
