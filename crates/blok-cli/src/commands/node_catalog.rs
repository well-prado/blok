//! `blokctl node search|add|upgrade|remove`: one node at a time from the BLOK catalog, either a
//! node published on its own (`nodes/<family>/<name>/` in the catalog, by `blokctl node publish`)
//! or one node of a connector, without the rest of it. The node is ejected as code the app owns,
//! tracked in `blocks/node-<family>-<name>.block.json` and pinned in `blok.lock` under `nodes`.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use blok_domain::{BlokError, ErrorCategory, worth};
use blok_registry::{BlockTemplate, BlokLockfile, add_block, remove_block, upgrade_block};
use serde_json::{Value, json};

use crate::commands::catalog::{
    Catalog, Kind, add_packages, collect, explain_connections, fail, lock, text,
};
use crate::commands::marketplace::enable_block_runtime;
use crate::project::{load_project_units, write_dynamic_workflow_schema};

/// The adapter a node's block manifest records: a node has no database adapter.
const ADAPTER: &str = "node";

/// `family/name@major`, split.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NodeId {
    pub(crate) family: String,
    pub(crate) name: String,
    pub(crate) major: u32,
}

impl NodeId {
    pub(crate) fn parse(id: &str) -> Result<Self, BlokError> {
        let bad = || {
            let msg = format!(
                "\"{id}\" is not a node id: write <family>/<name>@<major>, like text/slugify@1."
            );
            fail("node_id_invalid", msg, ErrorCategory::Validation)
        };
        let (path, major) = id.rsplit_once('@').ok_or_else(bad)?;
        let major: u32 = major.parse().map_err(|_| bad())?;
        let (family, name) = path.split_once('/').ok_or_else(bad)?;
        let segment = |s: &str| {
            !s.is_empty()
                && s.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
        };
        if major == 0 || !segment(family) || !segment(name) {
            return Err(bad());
        }
        Ok(Self {
            family: family.to_owned(),
            name: name.to_owned(),
            major,
        })
    }

    pub(crate) fn id(&self) -> String {
        format!("{}/{}@{}", self.family, self.name, self.major)
    }

    /// Where the node lives in an app and in a pack: `nodes/v1/text/slugify`.
    pub(crate) fn folder(&self) -> String {
        format!("nodes/v{}/{}/{}", self.major, self.family, self.name)
    }

    /// The block manifest's name: `node-text-slugify`, `node-text-slugify-v2` past major 1.
    fn slug(&self) -> String {
        let base = format!("node-{}-{}", self.family, self.name);
        if self.major == 1 {
            base
        } else {
            format!("{base}-v{}", self.major)
        }
    }
}

/// One node the catalog offers, published alone or as part of a connector.
pub(crate) struct Offer<'a> {
    pub(crate) id: String,
    pub(crate) version: String,
    /// `node`, or the connector that carries it.
    pub(crate) connector: Option<&'a str>,
    pub(crate) entry: &'a Value,
    pub(crate) contract: Value,
}

impl Offer<'_> {
    fn source(&self) -> String {
        self.connector
            .map_or_else(|| "node".to_owned(), |c| format!("connector {c}"))
    }

    pub(crate) fn keywords(&self) -> Vec<String> {
        let items = self.entry.get("keywords").and_then(Value::as_array);
        let words = items.into_iter().flatten().filter_map(Value::as_str);
        words.map(str::to_lowercase).collect()
    }

    fn as_json(&self) -> Value {
        let list = |key: &str| self.contract.get(key).cloned().unwrap_or(json!([]));
        json!({
            "id": self.id,
            "version": self.version,
            "source": self.source(),
            "description": text(&self.contract, "description"),
            "effects": list("effects"),
            "errors": list("errors"),
            "connections": self.contract.get("connections").cloned().unwrap_or(json!({})),
            "implements": self.contract.get("implements").cloned().unwrap_or(Value::Null),
            "add": format!("blokctl node add {}", self.id),
        })
    }
}

/// The whole contract of the catalog's node `id`, as published.
pub(crate) fn published_contract(catalog: &Catalog, id: &str) -> Option<Value> {
    let found = offers(catalog).into_iter().find(|offer| offer.id == id)?;
    Some(json!({ "from": found.source(), "contract": found.contract }))
}

/// Every node in the catalog: the published ones, then each connector's.
pub(crate) fn offers(catalog: &Catalog) -> Vec<Offer<'_>> {
    let mut all: Vec<Offer<'_>> = catalog
        .nodes
        .iter()
        .map(|entry| Offer {
            id: text(entry, "id").to_owned(),
            version: text(entry, "version").to_owned(),
            connector: None,
            entry,
            contract: entry.get("contract").cloned().unwrap_or_else(|| json!({})),
        })
        .collect();
    for entry in &catalog.connectors {
        let contracts = entry.get("nodes").and_then(Value::as_array);
        for contract in contracts.into_iter().flatten() {
            all.push(Offer {
                id: text(contract, "id").to_owned(),
                version: text(entry, "version").to_owned(),
                connector: Some(text(entry, "name")),
                entry,
                contract: contract.clone(),
            });
        }
    }
    all
}

/// None unless every word is found; the id counts most, then keywords, then the rest, and in each
/// the start of a word before the inside of one (BLOK-698).
fn score(offer: &Offer<'_>, words: &[String]) -> Option<usize> {
    let id = offer.id.to_lowercase();
    let keywords = offer.keywords();
    let rest = format!(
        "{} {} {}",
        text(offer.entry, "description"),
        text(offer.entry, "category"),
        offer.contract
    )
    .to_lowercase();
    words.iter().try_fold(1, |total, word| {
        let filed = keywords.iter().filter_map(|k| worth(2, k, word)).max();
        let points = worth(3, &id, word).max(filed).max(worth(1, &rest, word));
        Some(total + points?)
    })
}

/// How many nodes a search with words prints.
const MOST_SHOWN: usize = 20;

/// `blokctl node search [words..] [--json]`: the catalog's nodes that hold every word, best
/// first; a node published alone comes before a connector's node with the same score.
pub fn cmd_node_search(
    words: &[String],
    from: Option<&str>,
    as_json: bool,
) -> Result<String, BlokError> {
    let catalog = Catalog::open(from, None)?;
    let words: Vec<String> = words.iter().map(|w| w.to_lowercase()).collect();
    let all = offers(&catalog);
    let mut hits: Vec<(usize, &Offer<'_>)> = all
        .iter()
        .filter_map(|o| score(o, &words).map(|s| (s, o)))
        .collect();
    hits.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.connector.is_some().cmp(&b.1.connector.is_some()))
            .then_with(|| a.1.id.cmp(&b.1.id))
    });
    if as_json {
        let list: Vec<Value> = hits.iter().map(|(_, o)| o.as_json()).collect();
        return Ok(format!("{}\n", Value::Array(list)));
    }
    let families = families(&catalog, &all, &words);
    if hits.is_empty() && families.is_empty() {
        let msg = format!(
            "No node in {} matches \"{}\". Write one with `blokctl new node`, then share it with `blokctl node publish`.\n",
            catalog.source,
            words.join(" ")
        );
        return Ok(msg);
    }
    let mut out = String::new();
    if !families.is_empty() {
        out.push_str("Interfaces (a step names one; blok.json \"providers\" picks the node):\n");
        for (interface, providers) in &families {
            let about = interface.description.split(". ").next().unwrap_or("");
            let _ = writeln!(out, "{}  interface\n    {about}", interface.id);
            for o in providers {
                let _ = writeln!(out, "    - {}  {}@{}", o.id, o.source(), o.version);
            }
        }
        if !hits.is_empty() {
            out.push_str("Nodes:\n");
        }
    }
    let more = if words.is_empty() {
        0
    } else {
        hits.len().saturating_sub(MOST_SHOWN)
    };
    for (_, o) in hits.iter().take(hits.len() - more) {
        let about = text(&o.contract, "description");
        let about = about.split(". ").next().unwrap_or("");
        let effects = o.contract.get("effects").map(Value::to_string);
        let _ = writeln!(
            out,
            "{}  {}@{}  effects {}\n    {about}",
            o.id,
            o.source(),
            o.version,
            effects.unwrap_or_else(|| "[]".to_owned())
        );
    }
    if more > 0 {
        let _ = writeln!(
            out,
            "{more} more match less well: add a word, or list them all with --json."
        );
    }
    out.push_str("Add one with `blokctl node add <id>`.\n");
    Ok(out)
}

/// The family interfaces (the core's and the catalog's own `interfaces/`) whose id or
/// description holds every word, each with the catalog nodes that implement it; an interface
/// no node implements is left out, since no step could use it (ADR 0045).
fn families<'a, 'o>(
    catalog: &Catalog,
    all: &'a [Offer<'o>],
    words: &[String],
) -> Vec<(blok_domain::Interface, Vec<&'a Offer<'o>>)> {
    let interfaces = crate::project::load_interfaces(&catalog.root)
        .unwrap_or_else(|_| blok_domain::builtin_interfaces());
    interfaces
        .into_values()
        .filter(|i| {
            let hay = format!("{} {}", i.id, i.description).to_lowercase();
            words.iter().all(|w| hay.contains(w.as_str()))
        })
        .filter_map(|i| {
            let providers: Vec<&Offer<'o>> = all
                .iter()
                .filter(|o| text(&o.contract, "implements") == i.id)
                .collect();
            (!providers.is_empty()).then_some((i, providers))
        })
        .collect()
}

/// The files to eject for `offer`, as a block template named after the node id.
fn node_template(
    catalog: &Catalog,
    offer: &Offer<'_>,
    node: &NodeId,
) -> Result<BlockTemplate, BlokError> {
    let pack = catalog.root.join(text(offer.entry, "path"));
    let mut files = Vec::new();
    let mut folders = vec![pack.join(node.folder())];
    if offer.connector.is_some() {
        // A connector's nodes share the helpers in `nodes/v<major>/<connector>/lib/`.
        let lib = format!("nodes/v{}/{}/lib", node.major, node.family);
        folders.push(pack.join(lib));
    }
    for module in modules_used(&pack, &pack.join(node.folder()), &offer.id)? {
        if !folders.contains(&module) {
            folders.push(module);
        }
    }
    for folder in folders.iter().filter(|f| f.is_dir()) {
        collect(folder, &pack, &mut files)?;
    }
    if files.is_empty() {
        let msg = format!(
            "{} lists {} but has no {} folder.",
            catalog.source,
            offer.id,
            node.folder()
        );
        return Err(fail(
            "catalog_unreadable",
            msg,
            ErrorCategory::Configuration,
        ));
    }
    files.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    Ok(BlockTemplate {
        name: offer.id.clone(),
        slug: node.slug(),
        version: offer.version.clone(),
        description: text(&offer.contract, "description").to_owned(),
        supported_adapters: vec![ADAPTER.to_owned()],
        required_runtimes: runtimes(offer.entry, &files),
        files,
        adapter_files: std::collections::BTreeMap::new(),
        feature_files: std::collections::BTreeMap::new(),
    })
}

/// The folders of the pack's shared modules the node in `folder` uses, and the ones those use in
/// turn (BLOK-387). A module the pack does not have refuses the node: it could not load.
fn modules_used(pack: &Path, folder: &Path, id: &str) -> Result<Vec<PathBuf>, BlokError> {
    let modules = crate::isolation::modules_in(&pack.join("nodes"));
    let mut wanted = crate::isolation::modules_of_node(folder);
    let mut found: Vec<PathBuf> = Vec::new();
    while let Some(module) = wanted.pop() {
        let Some((root, uses)) = modules.get(&module) else {
            let msg = format!(
                "{id} uses the module {module}, which its pack in the catalog does not have."
            );
            return Err(fail(
                "node_module_missing",
                msg,
                ErrorCategory::Configuration,
            ));
        };
        if !found.contains(root) {
            found.push(root.clone());
            wanted.extend(uses.iter().cloned());
        }
    }
    Ok(found)
}

/// The runtimes that can run the node: the pack's `runtime`, else its handler's language.
pub(crate) fn runtimes(entry: &Value, files: &[blok_registry::BlockFile]) -> Vec<String> {
    if let Some(runtime) = entry.get("runtime").and_then(Value::as_str) {
        return vec![runtime.to_owned()];
    }
    let has = |ext: &str| files.iter().any(|f| f.relative_path.ends_with(ext));
    let needs_bun =
        |f: &blok_registry::BlockFile| crate::bun_only::needs_bun(&f.relative_path, &f.content);
    let list: &[&str] = if files.iter().any(needs_bun) {
        &["runtime.bun"]
    } else if has(".ts") {
        &["runtime.bun", "runtime.nodejs"]
    } else if has(".mjs") || has(".js") {
        &["runtime.nodejs", "runtime.bun"]
    } else if has(".py") {
        &["runtime.python3"]
    } else {
        &[]
    };
    list.iter().map(|r| (*r).to_owned()).collect()
}

/// Finds `id` in the catalog, at `version` when one is asked for.
fn find<'a>(
    all: &'a [Offer<'a>],
    catalog: &Catalog,
    id: &str,
    version: Option<&str>,
) -> Result<&'a Offer<'a>, BlokError> {
    let Some(offer) = all.iter().find(|o| o.id == id) else {
        let msg = format!(
            "There is no node {id} in {}. Search with `blokctl node search <words>`.",
            catalog.source
        );
        return Err(fail("node_not_found", msg, ErrorCategory::NotFound));
    };
    if let Some(want) = version.filter(|v| *v != offer.version) {
        let msg = format!(
            "{} has {id} at {}, not {want}. Pass --from <a catalog at that version>.",
            catalog.source, offer.version
        );
        return Err(fail("node_version_not_found", msg, ErrorCategory::NotFound));
    }
    Ok(offer)
}

/// `blokctl node add <family/name@major> [--version x.y.z]`: ejects that one node.
pub fn cmd_node_add(
    project_dir: &Path,
    id: &str,
    version: Option<&str>,
    from: Option<&str>,
    force: bool,
) -> Result<String, BlokError> {
    // An id that is wrong is said without asking the catalog.
    NodeId::parse(id)?;
    add_from(project_dir, &Catalog::open(from, None)?, id, version, force)
}

/// The same from a catalog already open, for a command that adds several.
pub(crate) fn add_from(
    project_dir: &Path,
    catalog: &Catalog,
    id: &str,
    version: Option<&str>,
    force: bool,
) -> Result<String, BlokError> {
    let node = NodeId::parse(id)?;
    let all = offers(catalog);
    let offer = find(&all, catalog, &node.id(), version)?;
    if let Some(connector) = offer.connector
        && block_manifest(project_dir, connector).exists()
    {
        {
            let msg = format!(
                "{id} is already in the app: it came with the connector {connector} (`blokctl upgrade connector {connector}`)."
            );
            return Err(fail("node_already_added", msg, ErrorCategory::Conflict));
        }
    }
    let template = node_template(catalog, offer, &node)?;
    let report = add_block(project_dir, &template, ADAPTER, force)?;
    let mut out = format!(
        "Added {} version {} from {} ({}): {} file(s) in {}, tracked in {}.\n",
        template.name,
        template.version,
        catalog.source,
        offer.source(),
        report.written_files.len(),
        node.folder(),
        report.manifest_path.display()
    );
    finish(project_dir, &template, catalog, offer, &mut out)?;
    Ok(out)
}

fn block_manifest(project_dir: &Path, slug: &str) -> PathBuf {
    project_dir.join(format!("blocks/{slug}.block.json"))
}

/// `blokctl node upgrade <id>`: the catalog's version, keeping the app's edits (3-way merge).
pub fn cmd_node_upgrade(
    project_dir: &Path,
    id: &str,
    version: Option<&str>,
    from: Option<&str>,
) -> Result<String, BlokError> {
    let node = NodeId::parse(id)?;
    let catalog = Catalog::open(from, None)?;
    let all = offers(&catalog);
    let offer = find(&all, &catalog, &node.id(), version)?;
    let template = node_template(&catalog, offer, &node)?;
    let report = upgrade_block(project_dir, &node.slug(), &template)?;
    let mut out = report.summary(id);
    finish(project_dir, &template, &catalog, offer, &mut out)?;
    Ok(out)
}

/// `blokctl node remove <id>`: removes the files the app has not edited.
pub fn cmd_node_remove(project_dir: &Path, id: &str, force: bool) -> Result<String, BlokError> {
    let node = NodeId::parse(id)?;
    let report = remove_block(project_dir, &node.slug(), force)?;
    let lock_path = project_dir.join("blok.lock");
    let mut lock = BlokLockfile::load_or_default(&lock_path)?;
    if lock.nodes.remove(&node.id()).is_some() {
        lock.save(&lock_path)?;
    }
    Ok(format!(
        "Removed {}: {} file(s); kept {} you edited (--force removes them too).\n",
        node.id(),
        report.removed_files.len(),
        report.kept_modified.len()
    ))
}

/// After add or upgrade: the lock, the packages, the runtime, the schema and what to bind.
fn finish(
    project_dir: &Path,
    template: &BlockTemplate,
    catalog: &Catalog,
    offer: &Offer<'_>,
    out: &mut String,
) -> Result<(), BlokError> {
    let about = catalog.about(offer.connector.unwrap_or_default(), offer.entry);
    lock(project_dir, template, &catalog.source, Kind::Node, about)?;
    let packages = add_packages(project_dir, offer.entry)?;
    if !packages.is_empty() {
        let _ = writeln!(
            out,
            "Added {} to package.json: run `bun install`.",
            packages.join(", ")
        );
    }
    if let Some(runtime) = enable_block_runtime(project_dir, &template.required_runtimes) {
        let _ = writeln!(out, "Enabled {runtime} in blok.json: the node runs on it.");
    }
    let loaded = load_project_units(project_dir)?;
    let _ = write_dynamic_workflow_schema(project_dir, &loaded.contracts);
    explain_connections(offer.entry, &loaded.contracts, out);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::NodeId;

    #[test]
    fn a_node_id_is_family_name_and_major() {
        let id = NodeId::parse("text/slugify@2").ok();
        assert_eq!(
            id.as_ref().map(NodeId::id),
            Some("text/slugify@2".to_owned())
        );
        assert_eq!(
            id.as_ref().map(NodeId::folder),
            Some("nodes/v2/text/slugify".to_owned())
        );
        for bad in [
            "slugify@1",
            "text/slugify",
            "text/slugify@0",
            "Text/x@1",
            "a/b/c@1",
        ] {
            assert!(NodeId::parse(bad).is_err(), "{bad}");
        }
    }
}
