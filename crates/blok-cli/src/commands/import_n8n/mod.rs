//! `blokctl import n8n <file.json>`: an exported n8n workflow as BLOK workflows. Each node becomes
//! a ready Node of BLOK or of the catalog, or a small handler that keeps n8n's lists of items; what
//! has no fair translation becomes a step that fails with the original's name. Made from n8n's
//! public documentation and exported files, never from its code.
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use blok_domain::{BlokError, ErrorCategory};
use serde_json::{Value, json};

use super::catalog::{Catalog, add_packages, cmd_add_recipe, text};
use super::marketplace::cmd_add_block;
use super::node_catalog::add_from;
use crate::project::BlokProjectConfig;

mod agents;
mod ai;
mod ask;
mod called;
mod export;
mod flow;
mod forms;
mod hooks;
mod http;
mod js;
mod lists;
mod made;
mod messages;
mod own;
mod pages;
mod paging;
mod python;
mod report;
mod rounds;
mod service;
mod sorts;
mod sql;
mod tables;
mod texts;
mod tools;
mod triggers;
mod vectors;

use export::{Node, OnError, Workflow};
use flow::{Flow, Output};
use made::{Code, Made, Shape};
use report::{Connection, Line, Report, Status};
use triggers::Start;

const ITEMS_FILE: &str = include_str!("files/items.mjs");
const SERVICES_FILE: &str = include_str!("files/services.mjs");
const TEXTS_FILE: &str = include_str!("files/texts.mjs");
const VECTORS_FILE: &str = include_str!("files/vectors.mjs");
const PAGES_FILE: &str = include_str!("files/pages.mjs");
const LISTS_FILE: &str = include_str!("files/lists.mjs");
const PYTHON_FILE: &str = include_str!("files/python.py");
const DATES_FILE: &str = include_str!("files/dates.mjs");
const JMESPATH_FILE: &str = include_str!("files/jmespath.mjs");

fn fail(code: &str, message: String) -> BlokError {
    BlokError::new(code, message, "cli.import", ErrorCategory::Configuration)
}

/// What `blokctl import n8n` was asked for.
#[derive(Debug, Clone, Copy, Default)]
pub struct ImportN8n<'a> {
    /// Exported workflows, or folders of them.
    pub files: &'a [PathBuf],
    /// The catalog the ready Nodes come from.
    pub from: Option<&'a str>,
    pub force: bool,
    pub json: bool,
}

/// One workflow, translated and not written yet.
struct Translated {
    wf: Workflow,
    made: Vec<Made>,
    out: Output,
    starts: Vec<(usize, Start)>,
}

/// Tells each workflow with an Error Trigger which ones of this import named it for their errors.
fn listen_to_failures(all: &mut [Workflow]) {
    let sent: Vec<(String, String)> = all
        .iter()
        .filter_map(|wf| Some((wf.errors_to.clone()?, wf.slug.clone())))
        .collect();
    for wf in all.iter_mut().filter(|wf| !wf.id.is_empty()) {
        let from = sent.iter().filter(|(to, _)| *to == wf.id);
        wf.hears = from.map(|(_, slug)| slug.clone()).collect();
    }
    let known: BTreeSet<String> = all.iter().map(|wf| wf.id.clone()).collect();
    for wf in all {
        // One that is here hears of it: nothing is left to say.
        wf.errors_to = wf.errors_to.take().filter(|id| !known.contains(id));
    }
}

pub fn cmd_import_n8n(project_dir: &Path, ask: &ImportN8n<'_>) -> Result<String, BlokError> {
    BlokProjectConfig::load(project_dir)?;
    let mut all = read_all(ask.files)?;
    called::take_out(&mut all);
    distinct_groups(&mut all);
    listen_to_failures(&mut all);
    tables::name_them(&mut all);
    let index = called::Index::of(&all);
    let mut done: Vec<Translated> = all.into_iter().map(|wf| translate(wf, &index)).collect();
    let tables = tables::gather(&mut done);
    let provider = one_provider(&mut done);
    for one in &done {
        refuse_to_overwrite(project_dir, &one.wf.slug, ask.force)?;
    }
    // Read only when something comes from it, or is missing and may have an answer there.
    let asks = |one: &Translated| {
        !one.catalog_nodes().is_empty() || one.made.iter().any(|m| !m.missing.is_empty())
    };
    let catalog = if done.iter().any(asks) {
        Catalog::open(ask.from, None)
    } else {
        Err(fail("catalog_not_read", "nothing asks for it".to_owned()))
    };
    let mut reports: Vec<Report> = done
        .iter()
        .map(|one| describe(one, catalog.as_ref().ok()))
        .collect();
    add_servers(project_dir, &done)?;
    let files = Files::new(project_dir);
    for one in &done {
        files.workflow(one)?;
    }
    files.shared(&done)?;
    tables::write(&files, project_dir, &tables)?;
    vectors::migrate(&files, project_dir, &done)?;
    lists::migrate(&files, project_dir, &done)?;
    pages::write(&files, project_dir, &done)?;
    let mut added = add_nodes(project_dir, &done, catalog);
    added.extend(add_channels(project_dir, &done, ask.from));
    added.extend(add_agent(project_dir, provider));
    // A block or a recipe writes in blok.json too.
    let mut config = BlokProjectConfig::load(project_dir)?;
    let codes = error_codes(project_dir, &done);
    configure(project_dir, &mut config, &reports, codes)?;
    for report in &mut reports {
        report.notes.extend(added.clone());
        let name = format!("import-n8n/{}.md", report.group);
        files.write(&name, &report.markdown())?;
    }
    if ask.json {
        return serde_json::to_string_pretty(&json!({ "workflows": reports }))
            .map_err(|e| BlokError::unexpected(e.to_string(), "cli.import"));
    }
    let mut out: String = reports.iter().map(Report::text).collect();
    out.push_str("The whole report is in import-n8n/. Next: blokctl check\n");
    Ok(out)
}

// ------------------------------------------------------------------ reading

fn read_all(paths: &[PathBuf]) -> Result<Vec<Workflow>, BlokError> {
    let mut files: Vec<PathBuf> = Vec::new();
    for path in paths {
        if path.is_dir() {
            let list = std::fs::read_dir(path)
                .map_err(|e| fail("import_unreadable", format!("{}: {e}", path.display())))?;
            let json = |p: &PathBuf| p.extension().is_some_and(|e| e == "json");
            let mut found: Vec<PathBuf> = list.flatten().map(|f| f.path()).filter(json).collect();
            found.sort();
            files.extend(found);
        } else {
            files.push(path.clone());
        }
    }
    if files.is_empty() {
        let msg = "No exported workflow to read. In n8n: the workflow's menu, Download.";
        return Err(fail("import_empty", msg.to_owned()));
    }
    let mut all = Vec::new();
    for file in &files {
        let wrong = |why: String| fail("import_unreadable", format!("{}: {why}", file.display()));
        let source = std::fs::read_to_string(file).map_err(|e| wrong(e.to_string()))?;
        let value: Value =
            serde_json::from_str(&source).map_err(|e| wrong(format!("it is not JSON ({e})")))?;
        let name = file
            .file_stem()
            .and_then(|n| n.to_str())
            .unwrap_or("workflow");
        // An export of several workflows is a list of them.
        let single = [value.clone()];
        let list: &[Value] = value.as_array().map_or(&single, Vec::as_slice);
        for one in list {
            all.push(export::read(one, name).map_err(wrong)?);
        }
    }
    Ok(all)
}

/// Two workflows never share a folder. `n8n` holds the shared files.
fn distinct_groups(all: &mut [Workflow]) {
    let mut taken = BTreeSet::from(["n8n".to_owned()]);
    for wf in all {
        wf.slug = export::free(&wf.slug, &mut taken);
    }
}

// ------------------------------------------------------------------ translating

fn translate(wf: Workflow, index: &called::Index) -> Translated {
    let mut made: Vec<Made> = (0..wf.nodes.len())
        .map(|at| finished(&wf, at, one(&wf, at, index)))
        .collect();
    connections(&wf, &mut made);
    let headers = reads_headers(&wf);
    let starts: Vec<(usize, Start)> = first(&wf)
        .into_iter()
        .map(|at| {
            let mut start = triggers::translate(&wf, at, headers);
            named(&mut start.code, &wf, &wf.nodes[at]);
            start.fit(&wf.slug);
            pages::who_waits(&wf, &made, at, &mut start);
            (at, start)
        })
        .collect();
    let mut flow = Flow::new(&wf, &mut made);
    for (at, start) in &starts {
        flow.trigger(*at, start, starts.len() > 1);
    }
    flow.tools();
    let out = std::mem::take(&mut flow.out);
    // What was only found missing while the steps were put together stops the run too.
    for one in &mut made {
        say_missing(one);
    }
    Translated {
        wf,
        made,
        out,
        starts,
    }
}

/// The triggers that become a workflow: a manual one only when no other does the same.
fn first(wf: &Workflow) -> Vec<usize> {
    let all: Vec<usize> = (0..wf.nodes.len())
        .filter(|at| wf.nodes[*at].is_trigger() && !wf.nodes[*at].disabled)
        .collect();
    let by_hand = |at: usize| matches!(wf.nodes[at].kind.as_str(), "manualTrigger" | "start");
    let runs = |at: usize| {
        let mut set = wf.reach(&[at], &BTreeSet::new());
        set.remove(&at);
        set
    };
    let others: Vec<BTreeSet<usize>> = all
        .iter()
        .filter(|at| !by_hand(**at))
        .map(|at| runs(*at))
        .collect();
    let mut out: Vec<usize> = all
        .into_iter()
        .filter(|at| !by_hand(*at) || !others.iter().any(|o| runs(*at).is_subset(o)))
        .collect();
    out.sort_by_key(|at| by_hand(*at));
    out
}

fn reads_headers(wf: &Workflow) -> bool {
    let read = |n: &Node| n.params.to_string().contains("headers");
    wf.nodes
        .iter()
        .any(|n| !n.is_trigger() && n.kind != "httpRequest" && read(n))
        || wf
            .nodes
            .iter()
            .any(|n| n.kind == "httpRequest" && n.params.to_string().contains(".headers"))
}

/// One node, without what every node has.
fn one(wf: &Workflow, at: usize, index: &called::Index) -> Result<Made, String> {
    let node = &wf.nodes[at];
    if node.is_trigger() {
        return Ok(Made::default());
    }
    if node.disabled {
        return Ok(Made {
            became: "turned off in n8n: what arrives goes on".to_owned(),
            ..Made::default()
        });
    }
    if wf.is_tool(at) {
        return Ok(tools::translate(wf, at, index));
    }
    if let Some(made) = vectors::translate(wf, at) {
        return made;
    }
    if let Some(made) = ai::translate(wf, at, index) {
        return made;
    }
    of_kind(wf, node, index)
}

/// What a node does, by its type.
fn of_kind(wf: &Workflow, node: &Node, index: &called::Index) -> Result<Made, String> {
    if ask::is_question(node) {
        return ask::translate(node);
    }
    match (node.kind.as_str(), node.word("resume")) {
        ("wait", "form") => return pages::page(wf, node),
        ("wait", "webhook") => return pages::hook(node),
        _ => {}
    }
    if let Some(made) = lists::translate(node) {
        return made;
    }
    if let Some(made) = own::translate(node) {
        return made;
    }
    if let Some(made) = texts::translate(node) {
        return made;
    }
    if let Some(made) = sql::translate(node) {
        return made;
    }
    match node.kind.as_str() {
        "form" => forms::translate(wf, node),
        "httpRequest" => http::translate(node),
        "dataTable" => tables::translate(node),
        "executeWorkflow" => called::translate(wf, node, index),
        _ => service::translate(node)
            .unwrap_or_else(|| Err(format!("\"{}\" has no translation", node.kind))),
    }
}

/// Gives a node what n8n lets every node have: its name, its errors, its retries.
fn finished(wf: &Workflow, at: usize, made: Result<Made, String>) -> Made {
    let node = &wf.nodes[at];
    let mut made = made.unwrap_or_else(Made::missing);
    let before = wf.before(at);
    for code in made.codes_mut() {
        code.js.find_steps(|name| wf.find(name).is_some(), &before);
    }
    let filled = |c: &&Code| c.js.scope.contains("$fromAI");
    if made.tool.is_none() && made.codes().iter().any(filled) {
        made.missing
            .push("$fromAI, which only the tool of an agent has".to_owned());
    }
    let is_server = made.tool.as_ref().is_some_and(|t| t.server.is_some());
    if !made.missing.is_empty() && matches!(made.shape, Shape::Skip) {
        let mut code = Code::new("pass", Vec::new(), js::Js::default());
        code.outputs = left_through(wf, at);
        made.outputs.clone_from(&code.outputs);
        made.shape = Shape::Step(Box::new(code));
    }
    if matches!(made.shape, Shape::Skip) && wf.is_read(&node.name) && !is_server {
        let mut code = Code::new("pass", Vec::new(), js::Js::default());
        code.outputs = vec!["items".to_owned()];
        made.shape = Shape::Step(Box::new(code));
    }
    if matches!(made.shape, Shape::Skip) {
        made.outputs = vec!["items".to_owned()];
    }
    tools::says(&mut made, wf.served_by(at).is_some());
    errors(node, &mut made);
    let outputs = made.outputs.clone();
    for code in made.codes_mut() {
        if !code.goes_on() {
            code.outputs.clone_from(&outputs);
        }
        named(code, wf, node);
    }
    say_missing(&mut made);
    made
}

/// The outputs something hangs from, for a node nobody knows.
fn left_through(wf: &Workflow, at: usize) -> Vec<String> {
    let last = wf
        .links
        .iter()
        .filter(|l| l.from == at)
        .map(|l| l.output)
        .max();
    match last {
        None | Some(0) => vec!["items".to_owned()],
        Some(last) => (0..=last).map(|n| format!("out{n}")).collect(),
    }
}

fn errors(node: &Node, made: &mut Made) {
    if node.on_error == OnError::Output {
        made.outputs.push("error".to_owned());
    }
    let goes_on = node.on_error != OnError::Stop;
    for code in made.codes_mut() {
        if goes_on && !code.uses_vectors() {
            code.option("onError", "true");
        }
        // An output of its own for errors gives the item's fields too, which this step alone has.
        if node.on_error == OnError::Output && code.make == "prepare" {
            code.option("asked", "true");
        }
        if node.once && !matches!(code.make, "results" | "onward") {
            code.option("once", "true");
        }
        if node.always && !code.goes_on() {
            code.option("always", "true");
        }
        if code.js.keeps_state {
            code.option("keepsState", "true");
        }
    }
    if let Shape::Service { call, .. } = &mut made.shape {
        // A run cannot go on past a question whose workflow has an undo.
        if goes_on && call.node == ask::ASK {
            made.review
                .push("a question that could not be asked ends the run".to_owned());
        } else {
            call.catches |= goes_on;
        }
    }
    if goes_on && matches!(made.shape, Shape::Chain { .. }) {
        made.review.push(
            "in n8n the workflow went on after an error of this step: here the run fails, once its calls were tried again".to_owned(),
        );
    }
}

/// The options every handler starts with.
fn named(code: &mut Code, wf: &Workflow, node: &Node) {
    let mut options = vec![("name", js::literal(&node.name))];
    let scope = |name: &str| code.js.scope.contains(name);
    let remembers = matches!(code.make, "unseen" | "forgotten");
    if scope("$workflow") || code.js.keeps_state || remembers {
        let id = if wf.id.is_empty() { &wf.slug } else { &wf.id };
        let parts = [js::literal(id), js::literal(&wf.name)];
        options.push((
            "workflow",
            format!("{{ id: {}, name: {} }}", parts[0], parts[1]),
        ));
    }
    let wants_zone = code.options.iter().any(|(name, _)| *name == "zone");
    code.options.retain(|(name, _)| *name != "zone");
    if code.js.uses_dates || wants_zone {
        options.push(("zone", js::literal(wf.zone.as_deref().unwrap_or("UTC"))));
    }
    if scope("$prevNode") {
        let before = wf.nodes.iter().position(|n| n.name == node.name);
        let link = wf.links.iter().find(|l| Some(l.to) == before);
        if let Some(link) = link {
            options.push(("input", js::literal(&wf.nodes[link.from].name)));
        }
    }
    if code.outputs != ["items"] && !matches!(code.make, "prepare" | "onward" | "start" | "asked") {
        options.push((
            "outputs",
            json!(code.outputs).to_string().replace("\",\"", "\", \""),
        ));
    }
    options.append(&mut code.options);
    code.options = options;
    code.about = format!(
        "The step \"{}\" of the n8n workflow \"{}\" ({}).",
        one_line(&node.name),
        one_line(&wf.name),
        node.kind
    );
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Makes the step stop where something is missing, saying what.
fn say_missing(made: &mut Made) {
    let mut why = made.missing.clone();
    for code in made.codes() {
        why.extend(code.js.pending.iter().cloned());
    }
    let mut seen = BTreeSet::new();
    why.retain(|w| seen.insert(w.clone()));
    made.missing = why;
    if made.missing.is_empty() {
        return;
    }
    let text = js::literal(&one_line(&made.missing.join("; ")));
    if let Some(code) = made.codes_mut().into_iter().next() {
        code.options.retain(|(name, _)| *name != "pending");
        code.option("pending", text);
    }
}

/// Gives each credential of the original a connection of its own when a service has several.
fn connections(wf: &Workflow, made: &mut [Made]) {
    let mut names: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (node, one) in wf.nodes.iter().zip(made.iter_mut()) {
        let model = wf.model_of(node).unwrap_or(node);
        let all = one.calls_mut().into_iter().flat_map(|(call, part)| {
            let owner = part.map_or(model, |at| &wf.nodes[at]);
            let label = owner.credentials.first().map_or("", |(_, name)| name);
            call.connect.iter_mut().map(move |one| (label, one))
        });
        for (label, (handle, name)) in all {
            if handle == "auth" {
                continue;
            }
            let known = names.entry(handle.clone()).or_default();
            if !known.iter().any(|k| k == label) {
                known.push(label.to_owned());
            }
            if known.first().is_some_and(|first| first != label) && !label.is_empty() {
                *name = export::slug(&format!("{handle} {label}"), handle);
            }
        }
    }
}

// ------------------------------------------------------------------ the report

fn describe(one: &Translated, catalog: Option<&Catalog>) -> Report {
    let mut report = Report {
        workflow: one.wf.name.clone(),
        group: one.wf.slug.clone(),
        workflows: one.out.workflows.keys().cloned().collect(),
        handlers: one.handlers().len(),
        env: one.env().into_iter().collect(),
        ..Report::default()
    };
    for (at, node) in one.wf.nodes.iter().enumerate().filter(|(_, n)| !n.added) {
        let line = line(one, at);
        if line.status == Status::Missing {
            suggest(node, catalog, &mut report.suggestions);
        }
        report.nodes.push(line);
    }
    report.notes.extend(one.out.notes.iter().cloned());
    report.connections = needed(one, catalog);
    if one.wf.errors_to.is_some() {
        report.notes.push(
            "This workflow had another one for its errors, which is not in this import: import the two together, or name this one in that one's `runs` trigger."
                .to_owned(),
        );
    }
    report.count();
    report
}

fn line(one: &Translated, at: usize) -> Line {
    let (node, made) = (&one.wf.nodes[at], &one.made[at]);
    let (mut status, mut notes, mut became) = (Status::Translated, Vec::new(), made.became.clone());
    let start = one.starts.iter().find(|(n, _)| *n == at).map(|(_, s)| s);
    let owners = one.wf.owners(at);
    if let Some(start) = start {
        (status, notes) = state(&start.missing, &start.review);
        "the workflow's trigger".clone_into(&mut became);
    } else if node.disabled || (node.is_trigger() && owners.is_empty()) {
        status = Status::NotUsed;
    } else if !owners.is_empty() {
        let carried = |owner: &usize| {
            one.out.placed.contains(owner)
                && one.made[*owner].missing.is_empty()
                && if !one.made[*owner].parts.is_empty() {
                    one.made[*owner].parts.contains(&at)
                } else if one.made[*owner].agent.is_some() {
                    agents::is_carried(&node.kind)
                        || (node.kind.starts_with("outputParser") && ai::is_carried(&node.kind))
                } else {
                    ai::is_carried(&node.kind)
                }
        };
        let names: Vec<&str> = owners
            .iter()
            .map(|o| one.wf.nodes[*o].name.as_str())
            .collect();
        became = format!("part of \"{}\"", names.join("\", \""));
        if made.tool.is_some() && one.out.placed.contains(&at) {
            became = format!("a tool of \"{}\"", names.join("\", \""));
            if !made.became.is_empty() {
                became = format!("{became}: {}", made.became);
            }
            (status, notes) = state(&made.missing, &made.review);
        } else if one.holders(at).is_empty() {
            status = Status::NotUsed;
        } else if !one.holders(at).iter().all(carried) {
            status = Status::Missing;
            notes.push(format!("it hangs from \"{}\"", names.join("\", \"")));
        }
    } else if one.out.placed.contains(&at) {
        (status, notes) = state(&made.missing, &made.review);
    } else {
        status = Status::NotUsed;
    }
    Line {
        name: node.name.clone(),
        kind: node.kind.clone(),
        status,
        became,
        notes,
    }
}

fn state(missing: &[String], review: &[String]) -> (Status, Vec<String>) {
    if !missing.is_empty() {
        (Status::Missing, missing.to_vec())
    } else if review.is_empty() {
        (Status::Translated, Vec::new())
    } else {
        (Status::Review, review.to_vec())
    }
}

/// Connectors of the catalog named like a service nobody translated.
fn suggest(node: &Node, catalog: Option<&Catalog>, out: &mut BTreeMap<String, Vec<String>>) {
    let squash = |s: &str| -> String {
        let kept = s.chars().filter(char::is_ascii_alphanumeric);
        kept.collect::<String>().to_ascii_lowercase()
    };
    let kind = squash(
        node.kind
            .trim_end_matches("Trigger")
            .trim_end_matches("Tool"),
    );
    let Some(catalog) = catalog else { return };
    let found = catalog.connectors.iter().find(|c| {
        let name = squash(text(c, "name"));
        name == kind || (name.len() > 4 && kind.contains(&name))
    });
    let Some(found) = found else { return };
    let nodes = found["nodes"].as_array().into_iter().flatten();
    let ids: Vec<String> = nodes
        .filter_map(|n| Some(format!("`{}`", n["id"].as_str()?)))
        .take(12)
        .collect();
    out.insert(node.kind.clone(), ids);
}

fn needed(one: &Translated, catalog: Option<&Catalog>) -> Vec<Connection> {
    let mut all: BTreeMap<String, Connection> = BTreeMap::new();
    let mut need = |handle: &str, name: &str, was: Option<&str>| {
        let entry = all.entry(name.to_owned()).or_insert_with(|| {
            let (provider, mut fields) = about_connection(handle, catalog);
            if name == "openweather-key" {
                fields = vec!["appid".to_owned()]; // the name of the key in the address
            }
            connection(name, &provider, fields)
        });
        if let Some(was) = was.filter(|w| !entry.was.iter().any(|k| k == w)) {
            entry.was.push(was.to_owned());
        }
    };
    for at in &one.out.placed {
        let made = &one.made[*at];
        if let Some(server) = made.tool.as_ref().and_then(|t| t.server.as_ref()) {
            need("mcp", &server.connection, None);
        }
        if let Some(provider) = made.agent {
            let model = one.wf.model_of(&one.wf.nodes[*at]);
            let was = model.and_then(|m| m.credentials.first());
            need(
                provider.name,
                provider.name,
                was.map(|(_, name)| name.as_str()),
            );
        }
        for (call, part) in made.calls() {
            let node = &one.wf.nodes[*at];
            let owner = match part {
                Some(part) => &one.wf.nodes[part],
                None => one.wf.model_of(node).unwrap_or(node),
            };
            let was = owner.credentials.first().map(|(_, name)| name.as_str());
            let in_address = call.fields.iter().any(|f| f == "queryAuth");
            for (handle, name) in &call.connect {
                let handle = if in_address { "queryAuth" } else { handle };
                need(handle, name, was);
            }
        }
    }
    for (at, start) in &one.starts {
        let was = one.wf.nodes[*at].credentials.first();
        for (handle, name) in &start.connections {
            need(handle, name, was.map(|(_, n)| n.as_str()));
        }
    }
    all.into_values().collect()
}

fn connection(name: &str, provider: &str, fields: Vec<String>) -> Connection {
    let given: Vec<String> = fields.iter().map(|f| format!("--field {f}=...")).collect();
    Connection {
        name: name.to_owned(),
        provider: provider.to_owned(),
        command: format!(
            "blokctl connection add {provider} --name {name} {}",
            given.join(" ")
        ),
        fields,
        was: Vec::new(),
    }
}

/// A connection's provider and the fields it must have, from the catalog's connector.
fn about_connection(handle: &str, catalog: Option<&Catalog>) -> (String, Vec<String>) {
    match handle {
        "auth" => return ("http".to_owned(), vec!["Authorization".to_owned()]),
        "queryAuth" => return ("http".to_owned(), vec!["key".to_owned()]),
        "basic" => {
            return (
                "custom".to_owned(),
                vec!["user".to_owned(), "password".to_owned()],
            );
        }
        "db" => return ("sql".to_owned(), vec!["url".to_owned()]),
        "custom" => return ("custom".to_owned(), vec!["value".to_owned()]),
        _ => {}
    }
    let found = catalog
        .into_iter()
        .flat_map(|c| &c.connectors)
        .find_map(|c| {
            let one = c.get("connections")?.get(handle)?;
            Some((c, one))
        });
    let Some((_, one)) = found else {
        return (handle.to_owned(), Vec::new());
    };
    let fields = one["fields"].as_object().into_iter().flatten();
    let must = fields.filter(|(_, about)| !about.as_str().unwrap_or("").starts_with("Optional"));
    let fields = must.map(|(name, _)| name.clone()).collect();
    (text(one, "provider").to_owned(), fields)
}

// ------------------------------------------------------------------ writing

impl Translated {
    /// Every handler by its name in the workflow's folder.
    fn handlers(&self) -> BTreeMap<String, Code> {
        let mut all = self.out.nodes.clone();
        let starts = |at: &usize| self.starts.iter().any(|(start, _)| start == at);
        for at in self.out.placed.iter().filter(|at| !starts(at)) {
            let slug = &self.wf.nodes[*at].slug;
            match &self.made[*at].shape {
                Shape::Step(code) | Shape::Wait(code) => {
                    all.insert(slug.clone(), (**code).clone());
                }
                Shape::Page { ask, hear } => {
                    all.insert(format!("{slug}-in"), (**ask).clone());
                    all.insert(slug.clone(), (**hear).clone());
                }
                Shape::Service {
                    prepare,
                    call,
                    results,
                } => {
                    if let Some(pages) = &call.pages {
                        all.insert(format!("{slug}-paging"), (**pages).clone());
                    }
                    all.insert(format!("{slug}-in"), (**prepare).clone());
                    all.insert(slug.clone(), (**results).clone());
                }
                Shape::Chain { prepare, links } => {
                    all.insert(format!("{slug}-in"), (**prepare).clone());
                    for (at, link) in links.iter().enumerate() {
                        let last = at + 1 == links.len();
                        all.insert(flow::link_name(slug, link, last), link.then.clone());
                    }
                }
                Shape::Skip | Shape::Loop { .. } => {}
            }
        }
        all
    }

    /// The steps in use that a part hangs from, through other parts. A chat trigger with a memory
    /// is none of them: n8n reads it to draw the conversation again, which is the page's work.
    fn holders(&self, part: usize) -> Vec<usize> {
        let mut seen = BTreeSet::new();
        let mut open = self.wf.owners(part);
        let mut out = Vec::new();
        while let Some(at) = open.pop() {
            if !seen.insert(at) {
                continue;
            }
            let above = self.wf.owners(at);
            if self.out.placed.contains(&at) {
                out.push(at);
            } else {
                open.extend(above);
            }
        }
        out
    }

    fn env(&self) -> BTreeSet<String> {
        let all = self.handlers();
        all.values().flat_map(|c| c.js.env.clone()).collect()
    }

    /// The Nodes of the catalog its workflows name.
    fn catalog_nodes(&self) -> BTreeSet<String> {
        let mut all = self.called();
        all.retain(|id| !id.starts_with("workflows/") && !BUILT_IN.contains(&id.as_str()));
        all
    }

    /// The ready Nodes and the other workflows its steps call.
    fn called(&self) -> BTreeSet<String> {
        let mut all: BTreeSet<String> = BTreeSet::new();
        for at in &self.out.placed {
            let calls = self.made[*at].calls();
            all.extend(calls.into_iter().map(|(call, _)| call.node.clone()));
            if let Some(provider) = self.made[*at].agent {
                all.insert(provider.node.to_owned());
                all.insert(agents::ANSWER.to_owned());
            }
            let tool = self.made[*at].tool.as_ref();
            if tool.is_some_and(|t| t.server.is_some()) {
                all.extend(["mcp/list-tools@1", "mcp/call-tool@1"].map(str::to_owned));
            }
        }
        all.extend(self.starts.iter().flat_map(|(_, s)| s.nodes.clone()));
        all
    }
}

/// The Nodes of the services table that come with BLOK.
const BUILT_IN: &[&str] = &[
    "db/query@1",
    "db/write@1",
    "http/request@1",
    "run/start@1",
    "csv/parse@1",
    "xlsx/read@1",
    "xlsx/write@1",
    "markdown/render@1",
];

fn refuse_to_overwrite(dir: &Path, group: &str, force: bool) -> Result<(), BlokError> {
    let taken = [format!("workflows/v1/{group}"), format!("nodes/v1/{group}")];
    match taken.iter().find(|p| dir.join(p).exists()) {
        Some(path) if !force => Err(fail(
            "import_exists",
            format!(
                "{path}/ already exists. --force writes the workflow again, over your changes."
            ),
        )),
        _ => Ok(()),
    }
}

/// The order a person reads the fields of a workflow or a contract in.
const ORDER: &[&str] = &[
    "$schema",
    "id",
    "name",
    "version",
    "description",
    "method",
    "path",
    "status",
    "query",
    "body",
    "trigger",
    "node",
    "each",
    "connect",
    "if",
    "else",
    "inputs",
    "input",
    "output",
    "errors",
    "effects",
    "connections",
    "uses",
    "reuse",
    "retries",
    "catch",
    "type",
    "properties",
    "required",
    "steps",
    "result",
];

/// JSON with its fields in that order, and short values in one line.
pub(crate) fn pretty(value: &Value, depth: usize, out: &mut String) {
    let one = value.to_string();
    if one.len() + depth * 2 < 72 && !one.contains("{\"") {
        out.push_str(&one.replace("\",\"", "\", \""));
        return;
    }
    let pad = "  ".repeat(depth + 1);
    match value {
        Value::Object(map) if !map.is_empty() => {
            let place = |k: &str| ORDER.iter().position(|o| *o == k).unwrap_or(ORDER.len());
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_by_key(|k| place(k));
            for (n, key) in keys.into_iter().enumerate() {
                out.push_str(if n == 0 { "{\n" } else { ",\n" });
                let _ = write!(out, "{pad}{}: ", json!(key));
                pretty(&map[key], depth + 1, out);
            }
            let _ = write!(out, "\n{}}}", "  ".repeat(depth));
        }
        Value::Array(list) if !list.is_empty() => {
            for (n, one) in list.iter().enumerate() {
                out.push_str(if n == 0 { "[\n" } else { ",\n" });
                out.push_str(&pad);
                pretty(one, depth + 1, out);
            }
            let _ = write!(out, "\n{}]", "  ".repeat(depth));
        }
        other => out.push_str(&other.to_string()),
    }
}

struct Files<'a> {
    dir: &'a Path,
}

/// A file of the runtime that only some steps need.
struct Part {
    name: &'static str,
    body: &'static str,
    about: &'static str,
    used: fn(&Code) -> bool,
    /// Whether it imports `n8n/lib@1`.
    on_lib: bool,
}

const PARTS: &[Part] = &[
    Part {
        name: "services",
        body: SERVICES_FILE,
        about: "n8n's fields of a service as a Node's input.",
        used: Code::uses_services,
        on_lib: true,
    },
    Part {
        name: "texts",
        body: TEXTS_FILE,
        about: "HTML as Markdown or a table, XML read and written, and n8n's dates.",
        used: Code::uses_texts,
        on_lib: false,
    },
    Part {
        name: "lists",
        body: LISTS_FILE,
        about: "What earlier runs saw, two lists compared, fields renamed and files unpacked.",
        used: Code::uses_lists,
        on_lib: true,
    },
    Part {
        name: "vectors",
        body: VECTORS_FILE,
        about: "Texts in pieces, their vectors, and the stores that keep them.",
        used: Code::uses_vectors,
        on_lib: true,
    },
    Part {
        name: "pages",
        body: PAGES_FILE,
        about: "What a run asks in the middle of its work: a page of a form, or a call it waits for.",
        used: Code::uses_pages,
        on_lib: true,
    },
];

impl<'a> Files<'a> {
    fn new(dir: &'a Path) -> Self {
        Self { dir }
    }

    fn write(&self, rel: &str, body: &str) -> Result<(), BlokError> {
        let path = self.dir.join(rel);
        let wrong = |e: std::io::Error| {
            BlokError::unexpected(format!("Could not write {rel}: {e}"), "cli.import")
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(wrong)?;
        }
        std::fs::write(&path, body).map_err(wrong)
    }

    fn json(&self, rel: &str, value: &Value) -> Result<(), BlokError> {
        let mut body = String::new();
        pretty(value, 0, &mut body);
        self.write(rel, &format!("{body}\n"))
    }

    fn workflow(&self, one: &Translated) -> Result<(), BlokError> {
        let group = &one.wf.slug;
        for (name, file) in &one.out.workflows {
            self.json(&format!("workflows/v1/{group}/{name}/{name}.json"), file)?;
        }
        for (name, code) in one.handlers() {
            let folder = format!("nodes/v1/{group}/{name}/{name}");
            let contract = code.contract(&format!("{group}/{name}@1"));
            self.json(&format!("{folder}.contract.json"), &contract)?;
            let ending = if code.python.is_some() { "py" } else { "mjs" };
            self.write(&format!("{folder}.{ending}"), &code.handler())?;
        }
        for at in &one.out.placed {
            if let Some(query) = &one.made[*at].query {
                let slug = &one.wf.nodes[*at].slug;
                self.write(
                    &format!("queries/{group}/{slug}.sql"),
                    &format!("{query}\n"),
                )?;
            }
        }
        for extra in one.starts.iter().flat_map(|(_, s)| &s.extra) {
            let folder = format!("nodes/v1/{group}/{name}/{name}", name = extra.slug);
            self.json(&format!("{folder}.contract.json"), &extra.contract)?;
            self.write(&format!("{folder}.mjs"), &extra.handler)?;
        }
        Ok(())
    }

    /// The files every imported step shares. One a person changed stays as it is.
    fn shared(&self, done: &[Translated]) -> Result<(), BlokError> {
        let uses = |wanted: fn(&Code) -> bool| {
            let all = done.iter().flat_map(|one| one.handlers().into_values());
            all.into_iter().any(|code| wanted(&code))
        };
        self.module(
            "lib",
            "items.mjs",
            ITEMS_FILE,
            &json!({
                "id": "n8n/lib@1",
                "description": "Lists of items, as the steps brought from n8n pass them on."
            }),
        )?;
        for one in PARTS.iter().filter(|part| uses(part.used)) {
            let mut about =
                json!({ "id": format!("n8n/{}@1", one.name), "description": one.about });
            if one.on_lib {
                about["uses"] = json!({ "modules": ["n8n/lib@1"] });
            }
            self.module(one.name, &format!("{}.mjs", one.name), one.body, &about)?;
        }
        if uses(|code| code.python.is_some()) {
            self.python(done)?;
        }
        if uses(|code| code.js.searches()) {
            self.on_npm(
                "jmespath",
                JMESPATH_FILE,
                "JMESPath queries, for the steps brought from n8n that search with one.",
                &json!({ "jmespath": "^0.16.0" }),
            )?;
        }
        if uses(|code| code.js.uses_dates) {
            self.on_npm(
                "dates",
                DATES_FILE,
                "Dates on Luxon, for the steps brought from n8n that read one.",
                &json!({ "luxon": "^3.7.2" }),
            )?;
        }
        Ok(())
    }

    /// A shared file that stands on a package of npm.
    fn on_npm(&self, name: &str, body: &str, about: &str, on: &Value) -> Result<(), BlokError> {
        let file = format!("{name}.mjs");
        self.module(
            name,
            &file,
            body,
            &json!({
                "id": format!("n8n/{name}@1"),
                "description": about,
                "uses": { "modules": ["n8n/lib@1"], "packages": on }
            }),
        )?;
        add_packages(self.dir, &json!({ "dependencies": on }))?;
        Ok(())
    }

    /// The file the steps in Python share, and the packages their code imports.
    fn python(&self, done: &[Translated]) -> Result<(), BlokError> {
        self.module(
            "python",
            "python.py",
            PYTHON_FILE,
            &json!({
                "id": "n8n/python@1",
                "description": "Lists of items, for the steps brought from n8n whose code is Python."
            }),
        )?;
        let before = std::fs::read_to_string(self.dir.join("requirements.txt")).unwrap_or_default();
        let mut all = before.clone();
        for code in done.iter().flat_map(|one| one.handlers().into_values()) {
            for package in code
                .python
                .iter()
                .flat_map(|own| own.packages().into_values())
            {
                let is_it = |line: &str| {
                    let rest = line.trim().strip_prefix(package);
                    rest.is_some_and(|rest| {
                        !rest.starts_with(|c: char| c.is_alphanumeric() || c == '-')
                    })
                };
                if !all.lines().any(is_it) {
                    if !all.is_empty() && !all.ends_with('\n') {
                        all.push('\n');
                    }
                    all.push_str(package);
                    all.push('\n');
                }
            }
        }
        if all == before {
            return Ok(());
        }
        self.write("requirements.txt", &all)
    }

    fn module(&self, name: &str, file: &str, body: &str, about: &Value) -> Result<(), BlokError> {
        let folder = format!("nodes/v1/n8n/{name}");
        if self.dir.join(&folder).join(file).exists() {
            return Ok(());
        }
        self.json(&format!("{folder}/module.json"), about)?;
        self.write(&format!("{folder}/{file}"), body)
    }
}

/// Every error the steps can fail with. A webhook of n8n answers 500 for any of them, so these get
/// a status once, in blok.json, instead of in each route.
fn error_codes(dir: &Path, done: &[Translated]) -> BTreeSet<String> {
    let mut codes: BTreeSet<String> = done
        .iter()
        .flat_map(|one| one.handlers().into_values())
        .flat_map(|code| code.errors())
        .map(str::to_owned)
        .collect();
    let handlers = done.iter().flat_map(|one| one.handlers().into_values());
    if handlers.into_iter().any(|code| code.wants_address()) {
        codes.insert("random_unavailable".to_owned());
    }
    let ready = blok_engine::system_contracts();
    let mut called: BTreeSet<String> = done.iter().flat_map(Translated::called).collect();
    if called.contains(ask::ASK) {
        // What the workflow that asks calls itself.
        called.extend(
            ["approvals/open@1", "approvals/close@1", "queue/enqueue@1"].map(str::to_owned),
        );
    }
    if called.contains(agents::ANSWER) {
        called.extend(agents::INSIDE.iter().map(|id| (*id).to_owned()));
    }
    for id in called {
        if let Some(node) = ready.iter().find(|n| n.id == id) {
            codes.extend(node.errors.iter().cloned());
            continue;
        }
        let folder = folder_of(&id);
        let name = folder.rsplit('/').next().unwrap_or_default().to_owned();
        let file = dir.join(&folder).join(format!("{name}.contract.json"));
        let read = std::fs::read_to_string(file).ok();
        let contract: Value = read
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        let errors = contract["errors"].as_array().into_iter().flatten();
        codes.extend(errors.filter_map(Value::as_str).map(str::to_owned));
    }
    codes
}

/// The MCP servers, in blok.json. Before any block is added: that loads the project, whose tools
/// name them.
fn add_servers(dir: &Path, done: &[Translated]) -> Result<(), BlokError> {
    let mut config = BlokProjectConfig::load(dir)?;
    let before = config.clone();
    for (_, start) in done.iter().flat_map(|one| &one.starts) {
        let Some((name, server)) = &start.server else {
            continue;
        };
        let mut server: blok_domain::McpServerConfig = serde_json::from_value(server.clone())
            .map_err(|why| fail("mcp_server_not_written", why.to_string()))?;
        let others = config
            .mcp
            .servers
            .iter()
            .filter(|(other, _)| *other != name);
        if others.clone().any(|(_, other)| other.path == server.path) {
            server.path = Some(format!("/mcp/{name}"));
        }
        config.mcp.servers.insert(name.clone(), server);
    }
    if config != before {
        config.save(dir)?;
    }
    Ok(())
}

/// The runtime and the environment names the steps need, in blok.json.
fn configure(
    dir: &Path,
    config: &mut BlokProjectConfig,
    reports: &[Report],
    codes: BTreeSet<String>,
) -> Result<(), BlokError> {
    let before = config.clone();
    for code in codes {
        let status = if code == "not_translated" { 501 } else { 500 };
        config.defaults.http_errors.entry(code).or_insert(status);
    }
    config
        .runtimes
        .enabled
        .entry("runtime.nodejs".to_owned())
        .or_default();
    if dir.join("nodes/v1/n8n/python").exists() {
        let runtimes = &mut config.runtimes.enabled;
        runtimes.entry("runtime.python3".to_owned()).or_default();
    }
    for name in reports.iter().flat_map(|r| &r.env) {
        if !config.env.contains(name) && !name.starts_with("BLOK_PUBLIC_") {
            config.env.push(name.clone());
        }
    }
    if *config != before {
        config.save(dir)?;
    }
    Ok(())
}

/// Brings the ready Nodes from the catalog, and says which ones could not come.
fn add_nodes(dir: &Path, done: &[Translated], catalog: Result<Catalog, BlokError>) -> Vec<String> {
    let wanted: BTreeSet<String> = done.iter().flat_map(Translated::catalog_nodes).collect();
    let missing: Vec<String> = wanted
        .into_iter()
        .filter(|id| !dir.join(folder_of(id)).exists())
        .collect();
    if missing.is_empty() {
        return Vec::new();
    }
    let catalog = match catalog {
        Ok(catalog) => catalog,
        Err(why) => {
            return vec![format!(
                "The catalog could not be read ({}). Bring its Nodes with: blokctl node add {}",
                why.message,
                missing.join(" && blokctl node add ")
            )];
        }
    };
    let mut notes = Vec::new();
    for id in missing {
        if let Err(why) = add_from(dir, &catalog, &id, None, false)
            && !dir.join(folder_of(&id)).exists()
        {
            notes.push(format!("{id} could not be added: {}", why.message));
        }
    }
    notes
}

/// Brings what asks a person: the block @blok/approvals, and how each channel is told.
fn add_channels(dir: &Path, done: &[Translated], from: Option<&str>) -> Vec<String> {
    let all = done.iter().flat_map(|one| {
        let placed = one.out.placed.iter();
        placed.filter_map(|at| Some((one.made[*at].asks_on?, one.wf.nodes[*at].kind.as_str())))
    });
    let mut channels: BTreeMap<&str, &str> = BTreeMap::new();
    for (channel, kind) in all {
        channels.entry(channel).or_insert(kind);
    }
    let here = |slug: &str| dir.join(format!("blocks/{slug}.block.json")).exists();
    let mut notes = Vec::new();
    let mut said = |made: Result<String, BlokError>, command: &str| {
        if let Err(why) = made {
            notes.push(format!("`{command}` did not work: {}", why.message));
        }
    };
    for (channel, kind) in channels {
        if channel != "email" {
            let recipe = format!("approvals-{channel}");
            if !here(&recipe) {
                let command = format!("blokctl add recipe {recipe}");
                said(cmd_add_recipe(dir, &recipe, from, None, false), &command);
            }
            continue;
        }
        let adapter = if kind == "emailSend" {
            "smtp"
        } else {
            "resend"
        };
        for (slug, adapter) in [("mail", adapter), ("approvals", "sql")] {
            if !here(slug) {
                let name = format!("@blok/{slug}");
                let command = format!("blokctl add block {name} --db {adapter}");
                said(cmd_add_block(dir, &name, adapter, false), &command);
            }
        }
    }
    notes
}

/// The provider the agents of this import answer through: `@blok/agent` has one, so an agent of
/// another one says so.
fn one_provider(done: &mut [Translated]) -> Option<agents::Provider> {
    let mut all: BTreeMap<&str, (usize, agents::Provider)> = BTreeMap::new();
    for one in done.iter() {
        for provider in one.out.placed.iter().filter_map(|at| one.made[*at].agent) {
            all.entry(provider.name).or_insert((0, provider)).0 += 1;
        }
    }
    let (_, most) = all.into_values().max_by_key(|(times, _)| *times)?;
    for made in done.iter_mut().flat_map(|one| &mut one.made) {
        if let Some(own) = made.agent.filter(|own| *own != most) {
            made.review.push(format!(
                "its model was {}'s, and @blok/agent answers through one provider, here {}: change the model, or the node of the step `reply` in workflows/agents/turn",
                own.name, most.name
            ));
        }
    }
    Some(most)
}

fn add_agent(dir: &Path, provider: Option<agents::Provider>) -> Vec<String> {
    let here = dir.join("blocks/agent.block.json").exists();
    let Some(provider) = provider.filter(|_| !here) else {
        return Vec::new();
    };
    match cmd_add_block(dir, "@blok/agent", provider.name, false) {
        Ok(_) => Vec::new(),
        Err(why) => vec![format!(
            "`blokctl add block @blok/agent --db {}` did not work: {}",
            provider.name, why.message
        )],
    }
}

fn folder_of(id: &str) -> String {
    let (name, major) = id.split_once('@').unwrap_or((id, "1"));
    format!("nodes/v{major}/{name}")
}
