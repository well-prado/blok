//! `blokctl doctor --reuse`: the reuse lint. Before an app grows a custom node, someone should ask
//! "does this already exist?": a built-in node (`db/query@1`, `http/request@1`, ...), an official
//! `@blok/*` block, or a tested connector from the catalog. This lint reads every custom node of the
//! project (its contract and its handler source), says which ones look like something that already
//! exists, and measures how many workflow steps run ready-made nodes.
//!
//! A node answers the question in its contract: `"reuse": { "checked": [..], "why": ".." }`.
//! `blokctl new node` writes that key empty, so a fresh node fails the lint until its author says
//! what they checked and why none of it fits; a finding on a node with a `why` is shown as answered
//! and does not fail.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use blok_domain::{
    BlokError, Branch, DB_READ, DB_TOUCH, Entry, ErrorCategory, NodeContract, Workflow,
};
use blok_registry::{BlokLockfile, builtin_block_catalog};
use serde::Serialize;
use serde_json::Value;

use crate::project::{BlokProjectConfig, load_project_units};

/// Handler source extensions, one per local runtime (ADR 0019).
const HANDLER_EXTS: [&str; 15] = [
    "mjs", "js", "ts", "py", "rb", "php", "ex", "exs", "go", "rs", "swift", "java", "kt", "cs",
    "dart",
];

/// Text in a handler that means it calls the project database.
const SQL_SIGNS: [&str; 5] = [
    "ctx.sql",
    "ctx[\"sql\"]",
    "ctx['sql']",
    "ctx->sql",
    "ctx[:sql]",
];

/// Text in a handler that means it calls an outside HTTP endpoint itself.
const HTTP_SIGNS: [&str; 21] = [
    "fetch(",
    "axios",
    "got(",
    "import requests",
    "requests.get(",
    "requests.post(",
    "requests.put(",
    "requests.patch(",
    "requests.delete(",
    "requests.request(",
    "requests.session(",
    "httpx",
    "urllib",
    "net/http",
    "reqwest",
    "httpclient",
    "http.request(",
    "faraday",
    "guzzle",
    "curl_",
    "req.get(",
];

/// Text in a handler that means it queues a job by hand: the queue table `queue/enqueue@1` writes.
/// Other `blok_*` tables are blocks' own (`blok_ledger_holds`), not a queue.
const QUEUE_SIGNS: [&str; 1] = ["blok_dispatch"];

/// Text in a handler that means it renders a template.
const TEMPLATE_SIGNS: [&str; 8] = [
    "handlebars",
    "mustache",
    "nunjucks",
    "jinja2",
    "liquidjs",
    "from \"ejs\"",
    "require(\"ejs\")",
    "<!doctype html",
];

/// Outside services the catalog is likely to have a tested connector for, by the module name a
/// handler imports (lower case) and the word to search the catalog with.
const SERVICES: [(&str, &str); 30] = [
    ("stripe", "stripe"),
    ("openai", "openai"),
    ("@anthropic-ai/sdk", "anthropic"),
    ("anthropic", "anthropic"),
    ("@slack/", "slack"),
    ("slack_sdk", "slack"),
    ("twilio", "twilio"),
    ("@sendgrid/", "sendgrid"),
    ("sendgrid", "sendgrid"),
    ("resend", "resend"),
    ("postmark", "postmark"),
    ("mailgun", "mailgun"),
    ("nodemailer", "smtp"),
    ("mongodb", "mongodb"),
    ("pymongo", "mongodb"),
    ("ioredis", "redis"),
    ("redis", "redis"),
    ("@aws-sdk/", "aws"),
    ("boto3", "aws"),
    ("@google-cloud/", "google"),
    ("googleapis", "google"),
    ("firebase", "firebase"),
    ("@supabase/", "supabase"),
    ("@octokit/", "github"),
    ("@notionhq/", "notion"),
    ("hubspot", "hubspot"),
    ("shopify", "shopify"),
    ("discord", "discord"),
    ("telegram", "telegram"),
    ("cloudinary", "cloudinary"),
];

/// Input properties that make one node several (`{"op": "create" | "update" | ...}`).
const OP_KEYS: [&str; 5] = ["op", "action", "operation", "mode", "kind"];

/// How many values an `op` enum needs before the node counts as several nodes in one.
const MULTI_OP_MIN: usize = 3;

/// One thing the lint found about a node.
#[derive(Debug, Clone, Serialize)]
pub struct ReuseFinding {
    pub node: String,
    pub code: &'static str,
    pub path: String,
    pub message: String,
    pub suggestion: String,
    /// The node's own answer (`reuse.why`), when it has one: the finding no longer fails.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answered: Option<String>,
}

/// Where the project's workflow steps get their nodes from.
#[derive(Debug, Default, Clone, Serialize)]
pub struct ReuseStats {
    pub steps: usize,
    pub builtin_steps: usize,
    pub ready_made_steps: usize,
    pub custom_steps: usize,
    pub custom_nodes: usize,
    /// Steps that run built-in or ready-made (block, connector, package) nodes, in percent.
    pub reuse_percent: u32,
}

/// The whole report, as `--json` prints it.
#[derive(Debug, Clone, Serialize)]
pub struct ReuseReport {
    pub ok: bool,
    pub stats: ReuseStats,
    /// The share of reused steps asked for with `--min`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_percent: Option<u32>,
    pub findings: Vec<ReuseFinding>,
    pub builtins: Vec<String>,
}

impl ReuseReport {
    /// Findings no node has answered yet.
    pub fn open(&self) -> usize {
        self.findings
            .iter()
            .filter(|f| f.answered.is_none() && f.code != "unused")
            .count()
    }

    fn below_min(&self) -> bool {
        self.min_percent
            .is_some_and(|min| self.stats.reuse_percent < min)
    }
}

/// `blokctl doctor --reuse [--min <percent>] [--json]`: fails while any finding is open, or while
/// fewer than `min` percent of the steps run built-in or ready-made nodes.
pub fn cmd_doctor_reuse(
    project_dir: &Path,
    min: Option<u32>,
    json: bool,
) -> Result<String, BlokError> {
    let mut report = reuse_report(project_dir)?;
    report.min_percent = min;
    report.ok = report.ok && !report.below_min();
    let text = if json {
        serde_json::to_string_pretty(&report)
            .map_err(|e| BlokError::unexpected(e.to_string(), "cli.doctor"))?
            + "\n"
    } else {
        render_report(&report)
    };
    if report.ok {
        return Ok(text);
    }
    Err(BlokError::new(
        "reuse_findings",
        text,
        "cli.doctor",
        ErrorCategory::Configuration,
    ))
}

/// Lints every custom node of the project at `project_dir`.
pub fn reuse_report(project_dir: &Path) -> Result<ReuseReport, BlokError> {
    let loaded = load_project_units(project_dir)?;
    let builtins: BTreeSet<String> = blok_engine::system_contracts()
        .into_iter()
        .map(|c| c.id)
        .collect();
    let origin = Origins::read(project_dir)?;
    let mut uses: BTreeMap<String, usize> = BTreeMap::new();
    let rules = access_steps(project_dir)?;
    for rule in &rules {
        if let Entry::Step(step) = rule {
            *uses.entry(step.node.clone()).or_default() += 1;
        }
    }
    for (_, wf) in &loaded.workflows {
        let mut nodes = Vec::new();
        let written = match wf.steps.split_first() {
            Some((first, rest)) if rules.contains(first) => rest,
            _ => &wf.steps[..],
        };
        step_nodes(written, &mut nodes);
        for node in nodes {
            *uses.entry(node.to_owned()).or_default() += 1;
        }
    }
    let outside_steps = nodes_outside_steps(project_dir, &loaded.workflows)?;
    let stats = stats(
        &uses,
        &builtins,
        &loaded.contract_paths,
        &origin,
        project_dir,
    );
    let mut findings = Vec::new();
    let mut custom = Vec::new();
    for (id, contract) in &loaded.contracts {
        let Some(path) = loaded.contract_paths.get(id) else {
            continue;
        };
        if origin.ready_made(id, path, project_dir) {
            continue;
        }
        let node = CustomNode::read(contract, path, project_dir)?;
        let runs = uses.contains_key(id) || outside_steps.contains(id);
        findings.extend(lint_node(&node, &builtins, &origin, runs));
        custom.push(node);
    }
    findings.extend(duplicates(&custom));
    let mut report = ReuseReport {
        ok: true,
        stats,
        min_percent: None,
        findings,
        builtins: builtins.into_iter().collect(),
    };
    report.ok = report.open() == 0;
    Ok(report)
}

/// The step of each access rule in blok.json (ADR 0060): written once there, so it counts once
/// and not in every workflow whose route names it.
fn access_steps(project_dir: &Path) -> Result<Vec<Entry>, BlokError> {
    let rules = BlokProjectConfig::load(project_dir)?.access;
    let steps = rules.values().filter_map(|rule| rule.step().ok().flatten());
    Ok(steps.map(Entry::Step).collect())
}

/// Nodes the host calls outside a step: a trigger's `auth.verify` and blok.json `realtime`.
fn nodes_outside_steps(
    project_dir: &Path,
    workflows: &[(String, Workflow)],
) -> Result<BTreeSet<String>, BlokError> {
    let realtime = BlokProjectConfig::load(project_dir)?.realtime;
    let mut nodes: BTreeSet<String> = realtime.authorize.into_values().collect();
    let sockets = realtime.socketio.map(|io| io.namespaces);
    for namespace in sockets.into_iter().flat_map(BTreeMap::into_values) {
        nodes.insert(namespace.connect.id().to_owned());
        nodes.extend(namespace.on.into_values());
        nodes.extend(namespace.disconnect.map(|node| node.id().to_owned()));
    }
    for trigger in workflows.iter().filter_map(|(_, wf)| wf.trigger.as_ref()) {
        let http = trigger.http.as_ref().and_then(|t| t.auth.as_ref());
        let mcp = trigger.mcp.as_ref().and_then(|t| t.auth.as_ref());
        nodes.extend(
            [http, mcp]
                .into_iter()
                .flatten()
                .filter_map(|a| a.verify.as_ref().map(|v| v.node.clone())),
        );
    }
    Ok(nodes)
}

/// Every node id the entries call, nested ones included.
fn step_nodes<'a>(entries: &'a [Entry], out: &mut Vec<&'a str>) {
    for entry in entries {
        match entry {
            Entry::Step(step) => {
                out.push(&step.node);
                step_nodes(step.on_error.as_deref().unwrap_or_default(), out);
                step_nodes(step.undo.as_deref().unwrap_or_default(), out);
            }
            Entry::Conditions { conditions } => {
                for branch in conditions {
                    let (Branch::If { steps, .. } | Branch::Else { steps }) = branch;
                    step_nodes(steps, out);
                }
            }
            Entry::Parallel { parallel } => step_nodes(parallel, out),
            Entry::Transaction(tx) => step_nodes(&tx.steps, out),
            Entry::Fail(_) | Entry::Wait(_) => {}
        }
    }
}

fn stats(
    uses: &BTreeMap<String, usize>,
    builtins: &BTreeSet<String>,
    paths: &BTreeMap<String, PathBuf>,
    origin: &Origins,
    project_dir: &Path,
) -> ReuseStats {
    let mut s = ReuseStats::default();
    for (node, count) in uses {
        s.steps += count;
        if builtins.contains(node) {
            s.builtin_steps += count;
        } else if paths
            .get(node)
            .is_some_and(|p| origin.ready_made(node, p, project_dir))
        {
            s.ready_made_steps += count;
        } else {
            s.custom_steps += count;
        }
    }
    s.custom_nodes = paths
        .iter()
        .filter(|(id, p)| !origin.ready_made(id, p, project_dir))
        .count();
    let reused = s.builtin_steps + s.ready_made_steps;
    s.reuse_percent = (reused * 100)
        .checked_div(s.steps)
        .map_or(0, |p| u32::try_from(p).unwrap_or(100));
    s
}

/// What the project took ready-made: ejected blocks, catalog connectors and recipes, packages.
struct Origins {
    blocks: BTreeSet<String>,
    ejected_blocks: BTreeSet<String>,
    catalog: BTreeSet<String>,
    /// Ids of the catalog nodes `blokctl node add` brought one by one.
    nodes: BTreeSet<String>,
}

impl Origins {
    fn read(project_dir: &Path) -> Result<Self, BlokError> {
        let blocks: BTreeSet<String> = builtin_block_catalog()
            .into_iter()
            .map(|b| b.slug)
            .collect();
        let ejected_blocks = blocks
            .iter()
            .filter(|slug| {
                project_dir
                    .join(format!("blocks/{slug}.block.json"))
                    .is_file()
            })
            .cloned()
            .collect();
        let lock = BlokLockfile::load_or_default(&project_dir.join("blok.lock"))?;
        let catalog = lock
            .connectors
            .keys()
            .chain(lock.recipes.keys())
            .map(|name| name.trim_start_matches("@blok/").to_owned())
            .collect();
        Ok(Self {
            blocks,
            ejected_blocks,
            catalog,
            nodes: lock.nodes.into_keys().collect(),
        })
    }

    /// A node that came from a block, the catalog or a package: tested elsewhere, not custom.
    fn ready_made(&self, id: &str, path: &Path, project_dir: &Path) -> bool {
        if self.nodes.contains(id) || path.starts_with(project_dir.join(".blok/packages")) {
            return true;
        }
        let domain = domain_of(id);
        self.ejected_blocks.contains(domain) || self.catalog.contains(domain)
    }
}

/// `shop` for `shop/create-order@1`, `shop/orders` for `shop/orders/list@1`.
fn domain_of(id: &str) -> &str {
    let bare = id.split('@').next().unwrap_or(id);
    bare.rsplit_once('/').map_or(bare, |(domain, _)| domain)
}

/// A custom node with what the lint needs from its folder.
struct CustomNode {
    id: String,
    path: String,
    contract: NodeContract,
    /// The handler sources, lower case, all joined.
    source: String,
    /// `source` without its comments: what the lint's signs are looked for in (BLOK-146).
    code: String,
    has_handler: bool,
    reuse: Option<Value>,
}

impl CustomNode {
    fn read(contract: &NodeContract, path: &Path, project_dir: &Path) -> Result<Self, BlokError> {
        let raw = std::fs::read_to_string(path).unwrap_or_default();
        let reuse = serde_json::from_str::<Value>(&raw)
            .ok()
            .and_then(|doc| doc.get("reuse").cloned());
        let sources = handler_files(path);
        let mut source = String::new();
        for file in &sources {
            let text = std::fs::read_to_string(file).map_err(|e| {
                BlokError::new(
                    "cli_io",
                    format!("read handler {}: {e}", file.display()),
                    "cli.doctor",
                    ErrorCategory::Internal,
                )
            })?;
            source.push_str(&text.to_lowercase());
            source.push('\n');
        }
        Ok(Self {
            id: contract.id.clone(),
            path: path
                .strip_prefix(project_dir)
                .unwrap_or(path)
                .display()
                .to_string(),
            contract: contract.clone(),
            code: without_comments(&source),
            source,
            has_handler: !sources.is_empty(),
            reuse,
        })
    }

    /// The node's answer to "does this already exist?", when it gave one.
    fn answer(&self) -> Option<String> {
        let why = self.reuse.as_ref()?.get("why")?.as_str()?.trim();
        (!why.is_empty()).then(|| why.to_owned())
    }

    fn has(&self, signs: &[&str]) -> bool {
        signs.iter().any(|s| contains_word(&self.code, s))
    }

    /// The catalog words for the outside services the handler imports or connects to.
    fn services(&self) -> BTreeSet<&'static str> {
        let mut found = BTreeSet::new();
        for (module, word) in SERVICES {
            let imported = ["\"", "'", "import ", "from ", "require "]
                .iter()
                .any(|lead| self.code.contains(&format!("{lead}{module}")));
            let connected = self.contract.connections.iter().any(|(alias, conn)| {
                alias.to_lowercase() == word || conn.provider.to_lowercase() == word
            });
            if imported || connected {
                found.insert(word);
            }
        }
        found
    }
}

/// `source` without whole-line comments (`//`, `#`, `/*`, `*`) and without what follows ` //` or
/// ` # ` on a line: "safe across concurrent requests." in a comment is not a call (BLOK-146).
fn without_comments(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    for line in source.lines() {
        let trimmed = line.trim_start();
        if ["//", "#", "/*", "*"]
            .iter()
            .any(|c| trimmed.starts_with(c))
        {
            continue;
        }
        let end = [" //", "\t//", " # ", "\t# "]
            .iter()
            .filter_map(|c| line.find(c))
            .min()
            .unwrap_or(line.len());
        out.push_str(&line[..end]);
        out.push('\n');
    }
    out
}

/// `needle` in `hay` where it starts a word: `got(` is not `forgot(`, `fetch(` not `prefetch(`.
fn contains_word(hay: &str, needle: &str) -> bool {
    let starts_word = needle.chars().next().is_some_and(char::is_alphanumeric);
    hay.match_indices(needle).any(|(at, _)| {
        !starts_word
            || hay[..at]
                .chars()
                .next_back()
                .is_none_or(|c| !(c.is_alphanumeric() || c == '_'))
    })
}

/// The handler files next to a contract: `<stem>.<ext>` first, else any source in the folder.
pub(crate) fn handler_files(contract_path: &Path) -> Vec<PathBuf> {
    let Some(dir) = contract_path.parent() else {
        return Vec::new();
    };
    let name = contract_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let stem = name
        .trim_end_matches(".contract.json")
        .trim_end_matches("contract.json");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .filter(|p| {
            p.extension()
                .is_some_and(|e| HANDLER_EXTS.contains(&e.to_string_lossy().as_ref()))
        })
        .collect();
    files.sort();
    let own: Vec<PathBuf> = files
        .iter()
        .filter(|p| {
            !stem.is_empty()
                && p.file_stem()
                    .is_some_and(|s| s.to_string_lossy().split('.').next() == Some(stem))
        })
        .cloned()
        .collect();
    if own.is_empty() { files } else { own }
}

fn finding(
    node: &CustomNode,
    code: &'static str,
    message: String,
    suggestion: String,
) -> ReuseFinding {
    ReuseFinding {
        node: node.id.clone(),
        code,
        path: node.path.clone(),
        message,
        suggestion,
        answered: node.answer(),
    }
}

/// Everything the lint says about one custom node.
fn lint_node(
    node: &CustomNode,
    builtins: &BTreeSet<String>,
    origin: &Origins,
    used: bool,
) -> Vec<ReuseFinding> {
    let mut out = Vec::new();
    out.extend(lint_block(node, origin));
    out.extend(lint_builtins(node, builtins));
    out.extend(lint_services(node));
    out.extend(lint_multi_op(node));
    if node.reuse.is_some() && node.answer().is_none() {
        out.push(finding(
            node,
            "reuse_unanswered",
            "its contract's \"reuse\" has no \"why\": nobody said why no built-in, block or connector fits".to_owned(),
            "Check `blokctl doctor --reuse` built-ins, `blokctl blocks list` and `blokctl node search <words>`, then write \"reuse\": { \"checked\": [..], \"why\": \"..\" }, or delete the node and use what exists".to_owned(),
        ));
    }
    if !used {
        out.push(finding(
            node,
            "unused",
            "no workflow step runs it".to_owned(),
            "Delete it, or wire it into a workflow".to_owned(),
        ));
    }
    out
}

fn lint_block(node: &CustomNode, origin: &Origins) -> Option<ReuseFinding> {
    let domain = domain_of(&node.id);
    let root = domain.split('/').next().unwrap_or(domain);
    if !origin.blocks.contains(root) || origin.ejected_blocks.contains(root) {
        return None;
    }
    Some(finding(
        node,
        "block",
        format!("\"{root}\" is what the official @blok/{root} block does"),
        format!("`blokctl add block @blok/{root} --db sql` and reuse its nodes and workflows"),
    ))
}

fn lint_builtins(node: &CustomNode, builtins: &BTreeSet<String>) -> Vec<ReuseFinding> {
    let mut out = Vec::new();
    let mut hint = |id: &str, code: &'static str, message: String, how: &str| {
        if builtins.contains(id) {
            out.push(finding(
                node,
                code,
                message,
                format!("Use the built-in {id}: {how}"),
            ));
        }
    };
    let services = node.services();
    let http = node.has(&HTTP_SIGNS);
    if node.has(&QUEUE_SIGNS) {
        hint(
            "queue/enqueue@1",
            "builtin_queue",
            "the handler queues a job by writing the queue table itself".to_owned(),
            "a step (inside the same `transaction` block as the rows it claims) with `delay`/`runAt` and an id that queues once",
        );
    } else if node.has(&SQL_SIGNS) && !http && services.is_empty() && only_db(&node.contract) {
        let (id, how) = sql_builtin(&node.contract);
        hint(
            id,
            "builtin_sql",
            "the handler only runs SQL on the project database".to_owned(),
            how,
        );
    }
    if http && services.is_empty() {
        hint(
            "http/request@1",
            "builtin_http",
            "the handler calls an HTTP endpoint itself".to_owned(),
            "the secret goes in its connection `auth`, a POST/PATCH is sent once unless `idempotencyHeader` (or `blokctl node search <service>` for a ready catalog node)",
        );
    }
    if node.has(&TEMPLATE_SIGNS) {
        hint(
            "render/template@1",
            "builtin_template",
            "the handler renders a template".to_owned(),
            "a `templates/<name>` file, escaped in `.html`",
        );
    }
    if node.has_handler && services.is_empty() && is_pure_reshape(node) {
        hint(
            "data/map@1",
            "builtin_map",
            "the handler has no effects, no connections and no I/O: it looks like it only reshapes data".to_owned(),
            "a step whose `inputs` build the new shape from `${..}` references",
        );
    }
    out
}

/// The built-in node that runs the SQL of a node with these effects, and how.
fn sql_builtin(contract: &NodeContract) -> (&'static str, &'static str) {
    let has = |effect: &str| contract.effects.iter().any(|e| e == effect);
    if has("db") {
        (
            "db/write@1",
            "a `queries/<name>.sql` file with `:name` parameters and `expect` on the row count; several writes go in one `transaction` block",
        )
    } else if has(DB_TOUCH) {
        (
            "db/touch@1",
            "a `queries/<name>.sql` file with `:name` parameters, for a write that may be lost or repeated",
        )
    } else {
        (
            "db/query@1",
            "a `queries/<name>.sql` file with `:name` parameters, the rows typed by the step's `output`",
        )
    }
}

/// Effects the project database alone covers.
fn only_db(contract: &NodeContract) -> bool {
    contract.connections.is_empty()
        && contract
            .effects
            .iter()
            .all(|e| ["db", DB_READ, DB_TOUCH].contains(&e.as_str()))
}

/// A short handler with no effects, connections, SQL, HTTP or loops: likely a reshape.
fn is_pure_reshape(node: &CustomNode) -> bool {
    const LOGIC: [&str; 9] = [
        "for ", "while ", "throw", "raise", "crypto", "math.", "date", "if ", "match ",
    ];
    node.contract.effects.is_empty()
        && node.contract.connections.is_empty()
        && !node.has(&SQL_SIGNS)
        && !node.has(&HTTP_SIGNS)
        && !node.has(&LOGIC)
        && !computes(&node.code)
        && !node.has(&[
            "from \"./",
            "from \"../",
            "from './",
            "from '../",
            "require(",
            "import .",
        ])
        && node.source.lines().filter(|l| !l.trim().is_empty()).count() <= 15
}

/// Whether the code does arithmetic, which `data/map@1` cannot. A `+` beside a quote joins texts,
/// as `${}` does in a template.
fn computes(code: &str) -> bool {
    let quote = |c: Option<char>| matches!(c, Some('"' | '\'' | '`'));
    let adds = code.match_indices(" + ").any(|(at, sign)| {
        !quote(code[..at].chars().next_back()) && !quote(code[at + sign.len()..].chars().next())
    });
    adds || [" * ", " - ", " / ", " % "]
        .iter()
        .any(|s| code.contains(s))
}

fn lint_services(node: &CustomNode) -> Vec<ReuseFinding> {
    node.services()
        .into_iter()
        .map(|word| {
            finding(
                node,
                "connector",
                format!("the handler talks to {word} itself"),
                format!("`blokctl node search {word}` (or `blokctl catalog search {word}`), then `blokctl node add <id>` or `blokctl add connector <name>`: catalog nodes are tested and pinned in blok.lock"),
            )
        })
        .collect()
}

fn lint_multi_op(node: &CustomNode) -> Option<ReuseFinding> {
    let doc = serde_json::to_value(&node.contract.input).ok()?;
    let props = doc.get("properties")?.as_object()?;
    let (key, values) = OP_KEYS.iter().find_map(|k| {
        let values = props.get(*k)?.get("enum")?.as_array()?;
        (values.len() >= MULTI_OP_MIN).then_some((*k, values.len()))
    })?;
    Some(finding(
        node,
        "multi_op",
        format!("its input \"{key}\" picks one of {values} operations: several nodes in one"),
        "Split it into one node per operation (or a built-in per operation), each with its own contract and errors".to_owned(),
    ))
}

/// Custom nodes with the same input and output schemas: one of them can probably go.
fn duplicates(nodes: &[CustomNode]) -> Vec<ReuseFinding> {
    let mut by_shape: BTreeMap<String, Vec<&CustomNode>> = BTreeMap::new();
    for node in nodes {
        let (Ok(input), Ok(output)) = (
            serde_json::to_string(&node.contract.input),
            serde_json::to_string(&node.contract.output),
        ) else {
            continue;
        };
        let fields = |schema: &blok_domain::JsonSchema| {
            serde_json::to_value(schema)
                .ok()
                .and_then(|v| {
                    v.get("properties")
                        .and_then(Value::as_object)
                        .map(serde_json::Map::len)
                })
                .unwrap_or(0)
        };
        if fields(&node.contract.input) == 0 || fields(&node.contract.output) == 0 {
            continue; // starters with no fields look alike and say nothing
        }
        by_shape
            .entry(format!("{input}|{output}"))
            .or_default()
            .push(node);
    }
    let mut out = Vec::new();
    for group in by_shape.values().filter(|g| g.len() > 1) {
        let ids: Vec<&str> = group.iter().map(|n| n.id.as_str()).collect();
        for node in group.iter().skip(1) {
            out.push(finding(
                node,
                "duplicate",
                format!("same input and output schemas as {}", ids[0]),
                format!(
                    "Reuse {} (or merge the two) instead of keeping both",
                    ids[0]
                ),
            ));
        }
    }
    out
}

/// The report as a person (or an agent) reads it.
pub fn render_report(report: &ReuseReport) -> String {
    let s = &report.stats;
    let mut out = format!(
        "Reuse: {} step(s), {} built-in, {} ready-made (block/connector/package), {} custom: {}% reused. {} custom node(s).\n",
        s.steps,
        s.builtin_steps,
        s.ready_made_steps,
        s.custom_steps,
        s.reuse_percent,
        s.custom_nodes
    );
    let open = report.open();
    if report.findings.is_empty() {
        out.push_str("No custom node looks like something that already exists.\n");
    }
    for f in &report.findings {
        let mark = match (&f.answered, f.code) {
            (_, "unused") => "·",
            (Some(_), _) => "✓",
            (None, _) => "✗",
        };
        let _ = writeln!(
            out,
            "  {mark} {} [{}] {}: {}",
            f.node, f.code, f.path, f.message
        );
        let _ = writeln!(out, "      {}", f.suggestion);
        if let Some(why) = &f.answered {
            let _ = writeln!(out, "      answered: {why}");
        }
    }
    if open > 0 {
        let _ = writeln!(out, "Built-in nodes: {}.", report.builtins.join(", "));
        let _ = writeln!(
            out,
            "{open} open finding(s). For each: use what exists, or answer in the node's contract: \"reuse\": {{ \"checked\": [\"db/query@1\", \"catalog: stripe\"], \"why\": \"..\" }}."
        );
    }
    if let Some(min) = report.min_percent.filter(|_| report.below_min()) {
        let _ = writeln!(
            out,
            "{}% of the steps are reused and --min asks for {min}%: move steps to built-in, block or catalog nodes.",
            s.reuse_percent
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("blok-reuse-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("blok.json"), r#"{"name":"t","version":"0.1.0"}"#).unwrap();
        dir
    }

    fn node(dir: &Path, id: &str, contract_extra: &str, handler: &str) {
        let stem = id.split('@').next().unwrap().rsplit('/').next().unwrap();
        let folder = dir.join("nodes/v1").join(stem);
        std::fs::create_dir_all(&folder).unwrap();
        let contract = format!(
            r#"{{"id":"{id}","input":{{"type":"object","properties":{{"id":{{"type":"string"}}}}}},"output":{{"type":"object","properties":{{"ok":{{"type":"boolean"}}}},"additionalProperties":false}},"errors":[]{contract_extra}}}"#
        );
        std::fs::write(folder.join(format!("{stem}.contract.json")), contract).unwrap();
        std::fs::write(folder.join(format!("{stem}.mjs")), handler).unwrap();
    }

    fn workflow(dir: &Path, nodes: &[&str]) {
        let steps: Vec<String> = nodes
            .iter()
            .enumerate()
            .map(|(i, n)| format!(r#"{{"name":"s{i}","node":"{n}","inputs":{{}}}}"#))
            .collect();
        let folder = dir.join("workflows/v1/wf");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            folder.join("wf.json"),
            format!(r#"{{"name":"wf","steps":[{}]}}"#, steps.join(",")),
        )
        .unwrap();
    }

    const SQL_ONLY: &str = "export default async function execute(input, ctx) {\n  const rows = await ctx.sql('SELECT 1', []);\n  return { ok: rows.length > 0 };\n}\n";

    fn codes(report: &ReuseReport, id: &str) -> Vec<&'static str> {
        report
            .findings
            .iter()
            .filter(|f| f.node == id)
            .map(|f| f.code)
            .collect()
    }

    #[test]
    fn a_node_that_only_runs_sql_points_at_db_query_and_fails_until_answered() {
        let dir = project("sql");
        node(&dir, "shop/list@1", r#","effects":["db.read"]"#, SQL_ONLY);
        workflow(&dir, &["shop/list@1", "db/query@1"]);
        let report = reuse_report(&dir).unwrap();
        assert!(!report.ok);
        let f = report
            .findings
            .iter()
            .find(|f| f.code == "builtin_sql")
            .unwrap();
        assert!(f.suggestion.contains("db/query@1"), "{}", f.suggestion);
        assert_eq!(report.stats.steps, 2);
        assert_eq!(report.stats.builtin_steps, 1);
        assert_eq!(report.stats.reuse_percent, 50);
        assert_eq!(
            cmd_doctor_reuse(&dir, None, false).unwrap_err().code,
            "reuse_findings"
        );

        node(
            &dir,
            "shop/list@1",
            r#","effects":["db.read"],"reuse":{"checked":["db/query@1"],"why":"pages with a cursor db/query cannot express"}"#,
            SQL_ONLY,
        );
        let report = reuse_report(&dir).unwrap();
        assert!(report.ok, "{report:?}");
        assert!(report.findings.iter().all(|f| f.answered.is_some()));
        assert!(
            cmd_doctor_reuse(&dir, None, false)
                .unwrap()
                .contains("answered: pages with a cursor")
        );
        // Half of the steps are built-in: enough for 50, not for 51.
        assert!(cmd_doctor_reuse(&dir, Some(50), false).is_ok());
        let low = cmd_doctor_reuse(&dir, Some(51), false).unwrap_err();
        assert!(low.message.contains("--min asks for 51%"), "{low:?}");
    }

    #[test]
    fn writes_point_at_db_write_and_hand_queued_jobs_at_queue_enqueue() {
        let dir = project("write");
        node(&dir, "shop/save@1", r#","effects":["db"]"#, SQL_ONLY);
        node(
            &dir,
            "shop/later@1",
            r#","effects":["db"]"#,
            "export default async function execute(i, ctx) { await ctx.sql('INSERT INTO blok_dispatch VALUES (1)', []); return { ok: true }; }",
        );
        workflow(&dir, &["shop/save@1", "shop/later@1"]);
        let report = reuse_report(&dir).unwrap();
        let save = report
            .findings
            .iter()
            .find(|f| f.node == "shop/save@1")
            .unwrap();
        assert!(save.suggestion.contains("db/write@1"));
        assert_eq!(codes(&report, "shop/later@1"), vec!["builtin_queue"]);
    }

    #[test]
    fn a_block_table_named_blok_is_not_a_queue() {
        let dir = project("ledger");
        node(
            &dir,
            "ledger/hold@1",
            r#","effects":["db"]"#,
            "export default async function execute(i, ctx) { await ctx.sql('INSERT INTO blok_ledger_holds (id) VALUES ($1)', [i.id]); return { ok: true }; }",
        );
        workflow(&dir, &["ledger/hold@1"]);
        let report = reuse_report(&dir).unwrap();
        assert!(!codes(&report, "ledger/hold@1").contains(&"builtin_queue"));
    }

    #[test]
    fn sdks_and_http_calls_point_at_the_catalog_and_http_request() {
        let dir = project("svc");
        node(
            &dir,
            "pay/charge@1",
            r#","effects":["payment"]"#,
            "import Stripe from \"stripe\";\nexport default async function execute(i, ctx) { return { ok: true }; }",
        );
        node(
            &dir,
            "hooks/post@1",
            r#","effects":["http"]"#,
            "export default async function execute(i, ctx) { const r = await fetch(i.url); return { ok: r.ok }; }",
        );
        workflow(&dir, &["pay/charge@1", "hooks/post@1"]);
        let report = reuse_report(&dir).unwrap();
        assert!(codes(&report, "pay/charge@1").contains(&"connector"));
        assert!(!codes(&report, "pay/charge@1").contains(&"builtin_map"));
        assert!(codes(&report, "hooks/post@1").contains(&"builtin_http"));
        let charge = report
            .findings
            .iter()
            .find(|f| f.code == "connector")
            .unwrap();
        assert!(charge.suggestion.contains("blokctl node search stripe"));
    }

    #[test]
    fn a_sum_is_not_a_reshape_and_a_joined_text_is() {
        let dir = project("sum");
        let code = |out: &str| format!("export default function execute(i) {{ return {out}; }}");
        node(&dir, "math/add@1", "", &code("{ sum: i.a + i.b }"));
        node(
            &dir,
            "demo/greet@1",
            "",
            &code("{ text: \"Hello, \" + i.name }"),
        );
        workflow(&dir, &["math/add@1", "demo/greet@1"]);
        let report = reuse_report(&dir).unwrap();
        assert!(!codes(&report, "math/add@1").contains(&"builtin_map"));
        assert!(codes(&report, "demo/greet@1").contains(&"builtin_map"));
    }

    #[test]
    fn words_in_comments_and_inside_other_names_are_not_http_calls() {
        let dir = project("image");
        node(
            &dir,
            "image/transform@1",
            "",
            "// image/transform@1: sharp's pipelines share nothing, so it is safe across concurrent requests.\n\
             import sharp from \"sharp\";\n\
             /* fetch( in a block comment */\n\
             const prefetch = (x) => x; const forgot = (x) => x;\n\
             export default async function execute(i) { const img = sharp(i.b); prefetch(1); forgot(2); // then got( nothing\n\
               return { contentBase64: (await img.toBuffer()).toString(\"base64\") }; }",
        );
        node(
            &dir,
            "py/fetch@1",
            r#","effects":["http"]"#,
            "import requests\ndef execute(i, ctx):\n    return {\"ok\": requests.get(i[\"url\"]).ok}\n",
        );
        workflow(&dir, &["image/transform@1", "py/fetch@1"]);
        let report = reuse_report(&dir).unwrap();
        assert!(
            !codes(&report, "image/transform@1").contains(&"builtin_http"),
            "{report:?}"
        );
        assert!(
            codes(&report, "py/fetch@1").contains(&"builtin_http"),
            "{report:?}"
        );
    }

    #[test]
    fn block_domains_duplicates_and_multi_op_nodes_are_found() {
        let dir = project("shape");
        let logic = "export default async function execute(i, ctx) { if (!i.id) throw new Error('x'); return { ok: true }; }";
        node(&dir, "auth/login@1", "", logic);
        node(&dir, "shop/a@1", "", logic);
        node(&dir, "shop/b@1", "", logic);
        let multi = r#"{"id":"shop/do@1","input":{"type":"object","properties":{"op":{"enum":["create","update","delete"]}}},"output":{"type":"object","properties":{"done":{"type":"boolean"}},"additionalProperties":false},"errors":[]}"#;
        std::fs::create_dir_all(dir.join("nodes/v1/do")).unwrap();
        std::fs::write(dir.join("nodes/v1/do/do.contract.json"), multi).unwrap();
        workflow(&dir, &["auth/login@1", "shop/a@1", "shop/b@1", "shop/do@1"]);
        let report = reuse_report(&dir).unwrap();
        assert!(codes(&report, "auth/login@1").contains(&"block"));
        assert!(
            codes(&report, "shop/a@1").contains(&"duplicate")
                || codes(&report, "shop/b@1").contains(&"duplicate")
        );
        assert_eq!(codes(&report, "shop/do@1"), vec!["multi_op"]);
    }

    #[test]
    fn ejected_blocks_and_catalog_connectors_count_as_ready_made() {
        let dir = project("ready");
        node(&dir, "auth/login@1", r#","effects":["db"]"#, SQL_ONLY);
        std::fs::create_dir_all(dir.join("blocks")).unwrap();
        std::fs::write(dir.join("blocks/auth.block.json"), "{}").unwrap();
        workflow(&dir, &["auth/login@1"]);
        let report = reuse_report(&dir).unwrap();
        assert!(report.ok, "{report:?}");
        assert!(report.findings.is_empty());
        assert_eq!(report.stats.ready_made_steps, 1);
        assert_eq!(report.stats.custom_nodes, 0);
        assert_eq!(report.stats.reuse_percent, 100);
    }

    #[test]
    fn a_catalog_node_added_alone_counts_as_ready_made_and_its_neighbours_do_not() {
        let dir = project("locked-node");
        let sdk = "import OpenAI from 'openai';\nexport default async () => ({});\n";
        node(&dir, "openai/chat@1", "", sdk);
        workflow(&dir, &["openai/chat@1"]);
        assert!(!reuse_report(&dir).unwrap().ok, "not in blok.lock yet");
        std::fs::write(
            dir.join("blok.lock"),
            r#"{"version":"1","packages":{},"nodes":{"openai/chat@1":{"version":"1.0.0","source":"x","integrity":"sha256:0000000000000000000000000000000000000000000000000000000000000000"}}}"#,
        )
        .unwrap();
        let report = reuse_report(&dir).unwrap();
        assert!(report.ok, "{report:?}");
        assert_eq!(report.stats.ready_made_steps, 1);
        assert_eq!(report.stats.custom_nodes, 0);
        node(&dir, "openai/mine@1", "", sdk);
        let report = reuse_report(&dir).unwrap();
        assert!(!report.ok, "a node of the app beside it is still read");
        assert_eq!(report.stats.custom_nodes, 1);
    }

    #[test]
    fn a_node_that_checks_keys_or_channels_is_used_without_a_step() {
        let dir = project("outside-steps");
        for id in ["keys/verify@1", "pages/channel@1", "pages/left@1"] {
            node(&dir, id, "", "export default async () => ({ ok: true });\n");
        }
        std::fs::write(
            dir.join("blok.json"),
            r#"{"name":"t","version":"0.1.0","realtime":{"authorize":{"page:":"pages/channel@1"}}}"#,
        )
        .unwrap();
        workflow(&dir, &["data/map@1"]);
        std::fs::write(
            dir.join("workflows/v1/wf/wf.json"),
            r#"{"name":"wf","trigger":{"http":{"method":"GET","path":"/wf","auth":{"mode":"required","verify":"keys/verify@1"}}},"steps":[]}"#,
        )
        .unwrap();
        let report = reuse_report(&dir).unwrap();
        assert!(!codes(&report, "keys/verify@1").contains(&"unused"));
        assert!(!codes(&report, "pages/channel@1").contains(&"unused"));
        assert!(codes(&report, "pages/left@1").contains(&"unused"));
    }

    #[test]
    fn a_scaffolded_node_fails_until_its_contract_says_why() {
        let dir = project("new");
        crate::commands::scaffold::cmd_new_node(&dir, "shop/quote@1", "nodejs").unwrap();
        let report = reuse_report(&dir).unwrap();
        assert!(codes(&report, "shop/quote@1").contains(&"reuse_unanswered"));
        assert!(!report.ok);
        let json = cmd_doctor_reuse(&dir, None, true).unwrap_err().message;
        let parsed: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed["ok"], false);
    }
}
