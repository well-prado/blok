//! `GET /__blok/api/v1/nodes` and `/nodes/<id>`: every node a workflow here can use or could, from
//! the project, BLOK, its blocks and its catalog, found by words in one search (BLOK-438).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, LazyLock};

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use blok_domain::{BlokError, NodeContract};
use serde::Deserialize;
use serde_json::{Value, json};

use super::links;
use super::words::{best, score, words};
use crate::studio_api::StudioState;
use crate::studio_api::shelf::{CatalogState, Facts, Offer, Offers, Shelf, Source, Tests};

/// The nodes that come with BLOK.
static BUILTIN: LazyLock<Vec<NodeContract>> = LazyLock::new(blok_engine::system_contracts);

const LIMIT: usize = 50;
const MOST: usize = 200;
/// Where a node may come from, in the order equal hits are shown.
const KINDS: [&str; 4] = ["project", "builtin", "block", "catalog"];

#[derive(Debug, Deserialize)]
pub(super) struct Ask {
    q: Option<String>,
    /// Kinds of source, comma-separated; all when absent.
    from: Option<String>,
    skip: Option<usize>,
    limit: Option<usize>,
}

pub(super) async fn list(
    State(state): State<StudioState>,
    Query(ask): Query<Ask>,
) -> (StatusCode, Json<Value>) {
    let from: Vec<String> = match &ask.from {
        Some(kinds) => kinds
            .split(',')
            .map(|kind| kind.trim().to_owned())
            .collect(),
        None => KINDS.map(str::to_owned).to_vec(),
    };
    if let Some(unknown) = from.iter().find(|kind| !KINDS.contains(&kind.as_str())) {
        let message = format!("\"{unknown}\" is not one of {}.", KINDS.join(", "));
        let body = json!({ "error": "invalid_request", "message": message });
        return (StatusCode::BAD_REQUEST, Json(body));
    }
    let shelf = on_shelf(&state, |shelf| (shelf.connected(), shelf.offers())).await;
    let (connected, offers) = shelf.map_or((None, Offers::default()), |(c, o)| (Some(c), o));
    let connected = with_stored(&state, connected).await;
    let words = words(ask.q.as_deref());
    let mut hits: Vec<(usize, usize, Known<'_>)> = every(&state, &offers)
        .filter_map(|known| {
            let rank = KINDS.iter().position(|kind| *kind == known.source.kind)?;
            let wanted = from.iter().any(|kind| *kind == known.source.kind);
            let score = wanted.then(|| known.score(&words)).flatten()?;
            Some((score, rank, known))
        })
        .collect();
    hits.sort_by(|(a, a_rank, a_node), (b, b_rank, b_node)| {
        let ids = a_node.contract.id.cmp(&b_node.contract.id);
        b.cmp(a).then(a_rank.cmp(b_rank)).then(ids)
    });
    let calls = uses(&state);
    let limit = ask.limit.unwrap_or(LIMIT).clamp(1, MOST);
    let page = hits.iter().skip(ask.skip.unwrap_or(0)).take(limit);
    let nodes: Vec<Value> = page
        .map(|(_, _, known)| {
            let used = calls.get(known.contract.id.as_str()).map_or(0, Vec::len);
            known.short(connected.as_ref(), used)
        })
        .collect();
    let body = json!({ "nodes": nodes, "total": hits.len(), "catalog": offers.catalog });
    (StatusCode::OK, Json(body))
}

/// The nodes the app has that answer `words`, as the search of everything shows them.
pub(super) fn found(state: &StudioState, words: &[String], most: usize) -> (Vec<Value>, usize) {
    let offers = Offers::default();
    let hits = every(state, &offers).filter_map(|known| Some((known.score(words)?, known)));
    let (page, total) = best(hits.collect(), most);
    let nodes = page.iter().map(|known| {
        json!({
            "id": known.contract.id, "title": title(known.contract),
            "description": known.contract.description, "source": known.source.kind,
        })
    });
    (nodes.collect(), total)
}

/// One node: all its contract says, where it is used, and what checked it.
pub(super) async fn get_node(
    State(state): State<StudioState>,
    Path(id): Path<String>,
) -> (StatusCode, Json<Value>) {
    let wanted = id.clone();
    let of_shelf = move |shelf: &dyn Shelf| {
        let (connected, offers) = (shelf.connected(), shelf.offers());
        (connected, offers, shelf.facts(&wanted))
    };
    let (connected, offers, facts) = match on_shelf(&state, of_shelf).await {
        Some((connected, offers, facts)) => (Some(connected), offers, Some(facts)),
        None => (None, Offers::default(), None),
    };
    let connected = with_stored(&state, connected).await;
    let Some(known) = every(&state, &offers).find(|known| known.contract.id == id) else {
        let message = match offers.catalog {
            CatalogState::Loading => format!("No node \"{id}\" yet: the catalog is on its way."),
            _ => format!("There is no node \"{id}\"."),
        };
        let body = json!({ "error": "node_not_found", "message": message });
        return (StatusCode::NOT_FOUND, Json(body));
    };
    let used = uses(&state).remove(id.as_str()).unwrap_or_default();
    let mut node = known.short(connected.as_ref(), used.len());
    node["contract"] = json!(known.contract);
    node["leavesAChange"] = json!(known.contract.leaves_a_change());
    node["usedBy"] = json!(used);
    if let Some(offer) = known.offer {
        node["fields"] = offer.fields.clone();
    } else if known.source.kind == "builtin" {
        let tests = builtin_tests(&id);
        node["facts"] = json!(Facts {
            tests,
            ..Facts::default()
        });
    } else {
        node["facts"] = json!(facts);
    }
    (StatusCode::OK, Json(node))
}

/// The cases BLOK's own releases run on a node that comes with it.
fn builtin_tests(id: &str) -> Option<Tests> {
    let files = blok_engine::system_node_tests().into_iter();
    let mut files = files.filter_map(|(_, raw)| serde_json::from_str::<Value>(raw).ok());
    let file = files.find(|file| file["node"] == id)?;
    let cases = file["cases"].as_array()?.iter();
    Some(Tests {
        cases: cases
            .filter_map(|case| case["name"].as_str().map(str::to_owned))
            .collect(),
        ..Tests::default()
    })
}

/// The connections in the folder and the ones the app keeps itself: the `db` store's and the
/// accounts people connected.
async fn with_stored(
    state: &StudioState,
    folder: Option<BTreeSet<String>>,
) -> Option<BTreeSet<String>> {
    let Some(panel) = state.connections.as_deref() else {
        return folder;
    };
    let listed = panel.list().await;
    let failed = |e: &BlokError| eprintln!("blok: reading the connections failed: {}", e.message);
    let rows = listed.inspect_err(failed).unwrap_or_default();
    let works = |row: &&Value| matches!(row["state"].as_str(), Some("ok" | "expiring" | "failing"));
    let names = rows.iter().filter(works).filter_map(|r| r["name"].as_str());
    let names = names.map(str::to_owned);
    Some(
        folder
            .unwrap_or_default()
            .into_iter()
            .chain(names)
            .collect(),
    )
}

/// Runs `read` away from the requests: the shelf reads files.
async fn on_shelf<T: Send + 'static>(
    state: &StudioState,
    read: impl FnOnce(&dyn Shelf) -> T + Send + 'static,
) -> Option<T> {
    let shelf = Arc::clone(state.shelf.as_ref()?);
    let read = tokio::task::spawn_blocking(move || read(shelf.as_ref()));
    let failed = |e: &dyn std::fmt::Display| {
        let e = BlokError::unexpected(e.to_string(), "studio.nodes");
        eprintln!("blok: reading the project's nodes failed: {}", e.message);
    };
    read.await.inspect_err(|e| failed(e)).ok()
}

/// A node, loaded or offered.
struct Known<'a> {
    contract: &'a NodeContract,
    source: Source,
    offer: Option<&'a Offer>,
}

/// What the app has loaded, then what it could add and does not have.
fn every<'a>(state: &'a StudioState, offers: &'a Offers) -> impl Iterator<Item = Known<'a>> {
    let loaded: BTreeSet<&str> = state.contracts.iter().map(|c| c.id.as_str()).collect();
    let here = |kind| {
        move |contract| Known {
            contract,
            source: Source {
                kind,
                name: None,
                version: None,
            },
            offer: None,
        }
    };
    let own = state.contracts.iter().map(here("project"));
    let builtin = BUILTIN.iter().map(here("builtin"));
    let offered = offers.nodes.iter().map(|offer| Known {
        contract: &offer.contract,
        source: offer.source.clone(),
        offer: Some(offer),
    });
    let more = builtin.chain(offered);
    own.chain(more.filter(move |known| !loaded.contains(known.contract.id.as_str())))
}

impl Known<'_> {
    /// The name counts most, then the keywords, then the rest.
    fn score(&self, words: &[String]) -> Option<usize> {
        let contract = self.contract;
        let name = format!("{} {}", contract.id, title(contract));
        let filed = self.offer.map(|offer| {
            let category = offer.category.as_deref().unwrap_or_default();
            format!("{} {category}", offer.keywords.join(" "))
        });
        let filed = filed.as_deref().unwrap_or_default();
        score(words, &[(3, &name), (2, filed), (1, &contract.description)])
    }

    /// What the palette shows.
    fn short(&self, connected: Option<&BTreeSet<String>>, used: usize) -> Value {
        let contract = self.contract;
        let connections: Vec<Value> = contract
            .connections
            .iter()
            .map(|(handle, needs)| {
                let set =
                    connected.map(|set| set.contains(handle) || set.contains(&needs.provider));
                json!({
                    "handle": handle,
                    "provider": needs.provider,
                    "optional": needs.optional,
                    // Unknown without the project's folder.
                    "connected": set,
                })
            })
            .collect();
        let mut out = json!({
            "id": contract.id,
            "title": title(contract),
            "family": contract.id.split('/').next(),
            "icon": contract.icon.as_ref().or_else(|| self.offer?.icon.as_ref()),
            "description": contract.description,
            "source": self.source,
            "effects": contract.effects,
            "connections": connections,
            "uses": used,
        });
        if let Some(interface) = &contract.implements {
            out["implements"] = json!(interface);
        }
        if let Some(offer) = self.offer {
            out["add"] = json!(offer.add);
            out["category"] = json!(offer.category);
        }
        out
    }
}

/// The contract's title, else its id's own words: `orders/create-invoice@2` is `Create invoice`.
fn title(contract: &NodeContract) -> String {
    if let Some(title) = &contract.title {
        return title.clone();
    }
    let path = contract.id.split('@').next().unwrap_or_default();
    let name = path.rsplit('/').next().unwrap_or_default();
    let words = name.replace(['-', '_'], " ");
    let mut letters = words.chars();
    let first = letters.next().map(|c| c.to_uppercase().to_string());
    first.unwrap_or_default() + letters.as_str()
}

/// The steps that call each node, by its id: the workflow, the step's JSON pointer and the nodes
/// of its undo.
fn uses(state: &StudioState) -> BTreeMap<&str, Vec<Value>> {
    let mut calls: BTreeMap<&str, Vec<Value>> = BTreeMap::new();
    for (id, workflow) in state.workflows.iter() {
        links::each_step(&workflow.steps, "/steps", &mut |step, at| {
            let mut used = json!({ "workflow": id, "at": at, "step": step.name });
            let mut undo = BTreeSet::new();
            links::each_step(
                step.undo.as_deref().unwrap_or_default(),
                "",
                &mut |step, _| {
                    undo.insert(step.node.as_str());
                },
            );
            if !undo.is_empty() {
                used["undo"] = json!(undo);
            }
            calls.entry(step.node.as_str()).or_default().push(used);
        });
    }
    calls
}
