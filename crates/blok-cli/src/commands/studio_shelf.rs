//! What Studio's catalog of blocks learns from the project's folder (BLOK-438): the files, tests
//! and proof of its nodes, the connections it has, and under `blokctl dev` the nodes of BLOK's
//! blocks and of its catalog, which is fetched once, the first time somebody opens the list.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use blok_domain::{BlokError, NodeContract};
use blok_registry::{
    BlockFile, BlockInstallManifest, BlockTemplate, BlokLockfile, builtin_block_catalog,
};
use blok_server::studio_api::shelf::{
    CatalogState, Checked, Draft, Facts, Offer, Offers, Shelf, Source, Tests, drawn,
};
use serde_json::{Value, json};

use crate::commands::catalog::{Catalog, text};
use crate::commands::engine_loader::load_secret_store;
use crate::commands::node_test::{read_test_file, test_path_for};
use crate::commands::prove::node_digest;
use crate::commands::release_notes::{CURRENT, Version};
use crate::commands::reuse::handler_files;
use crate::commands::self_update;
use crate::commands::test_record;
use crate::connection_store::accounts::from_catalog;
use crate::project::{
    BlokProjectConfig, ConnectionSecretsFile, IsolationMode, WorkflowReader,
    collect_files_with_suffix, is_workflow_test_file,
};

/// How long an unreachable catalog is left alone.
const TRY_AGAIN: Duration = Duration::from_secs(60);
/// How long the newest BLOK release known is good for.
const ASK_AGAIN: Duration = Duration::from_hours(12);

/// The name of each block, by its slug.
static BLOCK_NAMES: LazyLock<BTreeMap<String, String>> = LazyLock::new(|| {
    let blocks = builtin_block_catalog().into_iter();
    blocks.map(|block| (block.slug, block.name)).collect()
});

static BLOCKS: LazyLock<Arc<Vec<Offer>>> = LazyLock::new(|| {
    let blocks = builtin_block_catalog();
    Arc::new(blocks.iter().flat_map(of_block).collect())
});

/// The BLOK catalog in this process.
#[derive(Default)]
enum Fetched {
    #[default]
    Never,
    Loading,
    /// The blocks' nodes, then the catalog's; and its connectors and recipes.
    Ready(Arc<Vec<Offer>>, Arc<Value>),
    Failed(Instant),
}

pub(crate) struct ProjectShelf {
    dir: PathBuf,
    /// Whether nodes can be added here.
    adds: bool,
    jwt_secret: Option<String>,
    fetched: Arc<Mutex<Fetched>>,
    newest: Arc<Mutex<Newest>>,
}

/// The newest BLOK release, as it was when somebody last asked GitHub.
#[derive(Default)]
struct Newest {
    asked: Option<Instant>,
    version: Option<Version>,
}

impl ProjectShelf {
    pub(crate) fn new(dir: &Path, adds: bool, jwt_secret: Option<String>) -> Self {
        Self {
            dir: dir.to_path_buf(),
            adds,
            jwt_secret,
            fetched: Arc::default(),
            newest: Arc::default(),
        }
    }

    /// The contract of `id` in the project's folder.
    fn contracts(&self) -> Vec<PathBuf> {
        let mut files = Vec::new();
        for (folder, suffix) in [
            ("nodes", ".contract.json"),
            (".blok/packages", "contract.json"),
        ] {
            let _ = collect_files_with_suffix(&self.dir.join(folder), suffix, &mut files);
        }
        files
    }

    fn contract_of(&self, id: &str) -> Option<PathBuf> {
        self.contracts().into_iter().find(|path| {
            let text = std::fs::read_to_string(path).unwrap_or_default();
            serde_json::from_str::<Value>(&text).is_ok_and(|contract| contract["id"] == id)
        })
    }

    fn shown(&self, path: &Path) -> String {
        let inside = path.strip_prefix(&self.dir).unwrap_or(path);
        let parts = inside.iter();
        let parts: Vec<_> = parts.map(|part| part.to_string_lossy()).collect();
        parts.join("/")
    }

    /// The block, connector or catalog node whose manifest lists `file`.
    fn origin(&self, file: &str) -> Option<Source> {
        let mut manifests = Vec::new();
        collect_files_with_suffix(&self.dir.join("blocks"), ".block.json", &mut manifests).ok()?;
        let manifests = manifests.iter();
        let found = manifests
            .filter_map(|path| BlockInstallManifest::load(path).ok())
            .find(|manifest| manifest.files.contains_key(file))?;
        let block = found.name.starts_with("@blok/");
        Some(Source {
            kind: if block { "block" } else { "catalog" },
            name: Some(found.name),
            version: Some(found.version),
        })
    }

    fn tests(&self, id: &str, contract: &Path, digest: Option<&str>) -> Option<Tests> {
        let path = test_path_for(contract).filter(|path| path.is_file())?;
        // One that does not parse still shows, with no case.
        let cases = read_test_file(&path).map_or_else(|_| Vec::new(), |file| file.cases);
        let last = test_record::read(&self.dir).remove(id).map(|run| Checked {
            ok: run.failed.is_empty(),
            stale: run.digest.as_deref() != digest,
            at_ms: Some(run.at_ms),
            failed: run.failed,
        });
        Some(Tests {
            file: Some(self.shown(&path)),
            cases: cases.into_iter().map(|case| case.name).collect(),
            last,
        })
    }
}

/// The workflow `text` would be as the file `file` of the project in `dir`.
pub(crate) fn draft_in(
    dir: &Path,
    file: &str,
    text: &str,
    nodes: &[String],
) -> Result<Draft, BlokError> {
    let refuse = |why: &str| BlokError::invalid_input(format!("{file}: {why}"), "studio.draft");
    let mut parts = Path::new(file).components();
    let inside = parts
        .clone()
        .all(|part| matches!(part, Component::Normal(_)));
    if !inside || parts.next() != Some(Component::Normal("workflows".as_ref())) {
        return Err(refuse("a workflow's file is in the workflows/ folder."));
    }
    let mut reader = WorkflowReader::new(dir, nodes.iter());
    for id in nodes.iter().filter(|id| id.starts_with("workflows/")) {
        reader.add_workflow(id);
    }
    let read = reader.read_text(&dir.join(file), text)?;
    let (id, workflow) = read.ok_or_else(|| refuse("it holds no workflow."))?;
    let source = reader.sources().get(&id).cloned();
    let source = source.ok_or_else(|| refuse("it holds no workflow."))?;
    let project = BlokProjectConfig::load(dir).ok();
    let mode = project.as_ref().and_then(|p| p.verify).unwrap_or_default();
    let accepts = project.and_then(|mut p| p.verify_allow.remove(&id));
    Ok(Draft {
        accepts: (mode != IsolationMode::Off).then(|| accepts.unwrap_or_default()),
        strict: mode == IsolationMode::Strict,
        id,
        workflow,
        source,
    })
}

impl Shelf for ProjectShelf {
    fn connected(&self) -> Option<BTreeSet<String>> {
        // A connections file that cannot be read stops the app itself, which says why.
        let store = load_secret_store(&self.dir, self.jwt_secret.as_deref()).unwrap_or_default();
        let file = ConnectionSecretsFile::load_or_default(&self.dir).unwrap_or_default();
        let providers = file.connections.into_values().map(|c| c.provider);
        Some(store.names().map(str::to_owned).chain(providers).collect())
    }

    /// Asks in the background: the first look says nothing, and an unreachable GitHub says
    /// nothing either.
    fn newer_blok(&self) -> Option<String> {
        if !self.adds {
            return None;
        }
        let mut newest = locked(&self.newest);
        if newest.asked.is_none_or(|at| at.elapsed() > ASK_AGAIN)
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            newest.asked = Some(Instant::now());
            let slot = Arc::clone(&self.newest);
            runtime.spawn(async move {
                let client = self_update::http_client().ok()?;
                let release = self_update::resolve(&client, None).await.ok()?;
                locked(&slot).version = Some(release.version);
                Some(())
            });
        }
        let current = Version::parse(CURRENT)?;
        let newer = newest.version.as_ref().filter(|v| **v > current);
        newer.map(ToString::to_string)
    }

    fn packs(&self) -> Value {
        // It says where the catalog is, and fetches it the first time.
        let state = self.offers().catalog;
        let packs = match &*locked(&self.fetched) {
            Fetched::Ready(_, packs) => Arc::clone(packs),
            _ => Arc::default(),
        };
        let has = |slug: &str| {
            let manifest = self.dir.join(format!("blocks/{slug}.block.json"));
            let manifest = BlockInstallManifest::load(&manifest).ok()?;
            Some(manifest.version)
        };
        let of = |kind: &str, prefix: &str| -> Vec<Value> {
            let entries = packs[kind].as_array().into_iter().flatten();
            entries
                .map(|entry| {
                    let slug = format!("{prefix}{}", text(entry, "name"));
                    json!({
                        "name": entry["name"], "version": entry["version"],
                        "title": entry["title"], "titles": entry["titles"],
                        "description": entry["description"],
                        "category": entry["category"], "icon": entry["icon"],
                        "keywords": entry["keywords"], "nodes": entry["nodes"],
                        "blocks": entry["blocks"], "connectors": entry["connectors"],
                        "account": entry["account"], "workflows": entry["workflows"],
                        "has": has(&slug),
                    })
                })
                .collect()
        };
        let blocks = builtin_block_catalog();
        let blocks = blocks.iter().map(|block| {
            let parts = blok_registry::block_features(&block.slug).iter();
            let parts =
                parts.map(|part| json!({ "name": part.name, "description": part.description }));
            json!({
                "name": block.name, "version": block.version, "description": block.description,
                "adapters": block.supported_adapters, "with": parts.collect::<Vec<_>>(),
                "has": has(&block.slug),
            })
        });
        json!({
            "blocks": blocks.collect::<Vec<_>>(),
            "connectors": of("connectors", ""), "recipes": of("recipes", "recipe-"),
            "catalog": state,
        })
    }

    fn tables_made(&self) -> BTreeMap<String, Option<String>> {
        let mut files = Vec::new();
        collect_files_with_suffix(&self.dir.join("migrations"), ".sql", &mut files).ok();
        files.sort();
        let mut made = BTreeMap::new();
        for file in files {
            let name = file.file_stem().unwrap_or_default().to_string_lossy();
            let block = block_of(&name);
            for table in tables_created(&std::fs::read_to_string(&file).unwrap_or_default()) {
                made.entry(table).or_insert_with(|| block.clone());
            }
        }
        made
    }

    fn query(&self, name: &str) -> Option<String> {
        let path = self.dir.join("queries").join(format!("{name}.sql"));
        let mut parts = Path::new(name).components();
        let inside = parts.all(|part| matches!(part, Component::Normal(_)));
        inside.then(|| std::fs::read_to_string(path).ok())?
    }

    fn queries(&self) -> Vec<String> {
        let queries = crate::project::load_queries(&self.dir).unwrap_or_default();
        queries.into_keys().collect()
    }

    fn code_of(&self, nodes: &BTreeSet<&str>) -> BTreeMap<String, String> {
        // One look at the contracts for all of them: an app has hundreds.
        let contracts = self.contracts().into_iter();
        let code = contracts.filter_map(|path| {
            let text = std::fs::read_to_string(&path).ok()?;
            let contract: Value = serde_json::from_str(&text).ok()?;
            let id = contract["id"].as_str().filter(|id| nodes.contains(id))?;
            let code = std::fs::read_to_string(handler_files(&path).first()?).ok()?;
            Some((id.to_owned(), code))
        });
        code.collect()
    }

    fn offers(&self) -> Offers {
        if !self.adds {
            return Offers::default();
        }
        let mut fetched = locked(&self.fetched);
        let blocks = |catalog| Offers {
            nodes: Arc::clone(&BLOCKS),
            catalog,
        };
        match &*fetched {
            Fetched::Ready(nodes, _) => Offers {
                nodes: Arc::clone(nodes),
                catalog: CatalogState::Ready,
            },
            Fetched::Loading => blocks(CatalogState::Loading),
            Fetched::Failed(at) if at.elapsed() < TRY_AGAIN => blocks(CatalogState::Unreachable),
            Fetched::Failed(_) | Fetched::Never => {
                *fetched = Fetched::Loading;
                let slot = Arc::clone(&self.fetched);
                std::thread::spawn(move || {
                    let got = fetch();
                    *locked(&slot) = got;
                });
                blocks(CatalogState::Loading)
            }
        }
    }

    fn draft(&self, file: &str, text: &str, nodes: &[String]) -> Result<Draft, BlokError> {
        draft_in(&self.dir, file, text, nodes)
    }

    fn facts(&self, id: &str) -> Facts {
        let Some(contract) = self.contract_of(id) else {
            return Facts::default();
        };
        let digest = contract.parent().and_then(|dir| node_digest(dir).ok());
        let digest = digest.map(|digest| digest.to_string());
        let lock = BlokLockfile::load_or_default(&self.dir.join("blok.lock")).unwrap_or_default();
        let proved = lock.proofs.get(id).map(|proof| Checked {
            ok: true,
            stale: digest != Some(proof.node.to_string()),
            at_ms: None,
            failed: Vec::new(),
        });
        let file = self.shown(&contract);
        Facts {
            handler: handler_files(&contract).first().map(|h| self.shown(h)),
            from: self.origin(&file),
            tests: self.tests(id, &contract, digest.as_deref()),
            file: Some(file),
            proved,
        }
    }
}

fn locked<T>(slot: &Mutex<T>) -> MutexGuard<'_, T> {
    slot.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The block whose migration a file is: a block's are ejected as `0007_blok_auth_3.sql`.
fn block_of(migration: &str) -> Option<String> {
    let (number, name) = migration.split_once('_')?;
    let of_block = number.chars().all(|c| c.is_ascii_digit());
    let name = name.strip_prefix("blok_").filter(|_| of_block)?;
    let slug = name.split(['_', '.']).next()?;
    BLOCK_NAMES.get(slug).cloned()
}

/// The tables the SQL of a migration makes.
fn tables_created(sql: &str) -> Vec<String> {
    let lines = sql
        .lines()
        .map(|line| line.split("--").next().unwrap_or_default());
    let sql = lines.collect::<Vec<_>>().join("\n");
    let words = sql.split(|c: char| !(c.is_alphanumeric() || c == '_'));
    let words: Vec<&str> = words.filter(|word| !word.is_empty()).collect();
    let is = |at: usize, word: &str| words.get(at).is_some_and(|w| w.eq_ignore_ascii_case(word));
    let mut tables = Vec::new();
    for at in 0..words.len() {
        if !is(at, "create") {
            continue;
        }
        let mut name = at + 1 + usize::from(is(at + 1, "unlogged"));
        if !is(name, "table") {
            continue;
        }
        name += 1;
        if is(name, "if") {
            name += 3;
        }
        name += usize::from(is(name, "public"));
        tables.extend(words.get(name).map(|word| (*word).to_owned()));
    }
    tables
}

/// The catalog's nodes. A clone is deleted once it is read.
fn fetch() -> Fetched {
    let catalog = match Catalog::open(None, None) {
        Ok(catalog) => catalog,
        Err(e) => {
            eprintln!("blok: Studio shows no node of the catalog: {}", e.message);
            return Fetched::Failed(Instant::now());
        }
    };
    let offers = crate::commands::node_catalog::offers(&catalog);
    let nodes = offers.iter().filter_map(of_catalog);
    let nodes = BLOCKS.iter().cloned().chain(nodes).collect();
    let mut packs = json!({ "connectors": catalog.connectors, "recipes": catalog.recipes });
    for entry in packs["connectors"].as_array_mut().into_iter().flatten() {
        let own = catalog.connector(text(entry, "name"));
        entry["account"] = own.map_or(Value::Null, |own| account_of(&own));
    }
    for entry in packs["recipes"].as_array_mut().into_iter().flatten() {
        entry["workflows"] = workflows_of(&catalog.root.join(text(entry, "path")));
    }
    Fetched::Ready(Arc::new(nodes), Arc::new(packs))
}

/// The workflows in a recipe's folder, as Studio draws them. One this BLOK cannot read is left out:
/// `add recipe` says why.
fn workflows_of(recipe: &Path) -> Value {
    let mut files = Vec::new();
    let _none = collect_files_with_suffix(&recipe.join("workflows"), ".json", &mut files);
    files.sort();
    let mut reader = WorkflowReader::new(recipe, std::iter::empty());
    let files = files.iter().filter(|path| !is_workflow_test_file(path));
    let read = files.filter_map(|path| reader.read(path).ok().flatten());
    read.map(|(id, workflow)| drawn(&id, &workflow)).collect()
}

/// What signing in to a connector takes: the client connection's name and fields. `null` for one
/// that asks for a key.
fn account_of(connector: &Value) -> Value {
    let Some(fields) = from_catalog::client_fields(connector) else {
        return Value::Null;
    };
    let fields = fields.into_iter();
    let fields = fields.map(|(name, optional)| json!({ "name": name, "optional": optional }));
    json!({
        "client": from_catalog::client_name(connector),
        "fields": fields.collect::<Vec<_>>(),
    })
}

/// `None` for an entry this BLOK cannot read, which `blokctl node add` would refuse too.
fn of_catalog(offer: &crate::commands::node_catalog::Offer<'_>) -> Option<Offer> {
    let contract: NodeContract = serde_json::from_value(offer.contract.clone()).ok()?;
    let filled = |key: &str| Some(text(offer.entry, key).to_owned()).filter(|t| !t.is_empty());
    let connections = offer.entry["connections"].as_object();
    let fields = connections.into_iter().flatten();
    let fields = fields.filter(|(handle, _)| contract.connections.contains_key(*handle));
    Some(Offer {
        fields: fields
            .map(|(handle, connection)| (handle.clone(), connection["fields"].clone()))
            .collect(),
        source: Source {
            kind: "catalog",
            name: offer.connector.map(str::to_owned),
            version: Some(offer.version.clone()),
        },
        add: format!("blokctl node add {}", offer.id),
        category: filled("category"),
        icon: filled("icon"),
        keywords: offer.keywords(),
        contract,
    })
}

/// The nodes of a block, on the project's database, and of each of its optional features.
fn of_block(block: &BlockTemplate) -> Vec<Offer> {
    let add = if block.supported_adapters.iter().any(|a| a == "sql") {
        format!("blokctl add block {} --db sql", block.name)
    } else {
        format!("blokctl add block {}", block.name)
    };
    let of = |files: &[BlockFile], add: &str| -> Vec<Offer> {
        let contracts = files
            .iter()
            .filter(|file| file.relative_path.ends_with(".contract.json"));
        let contracts = contracts.filter_map(|file| serde_json::from_str(&file.content).ok());
        let offer = |contract: NodeContract| Offer {
            contract,
            source: Source {
                kind: "block",
                name: Some(block.name.clone()),
                version: Some(block.version.clone()),
            },
            add: add.to_owned(),
            category: None,
            icon: None,
            keywords: vec![block.name.clone()],
            fields: Value::Null,
        };
        contracts.map(offer).collect()
    };
    let mut nodes = of(&block.files_for("sql"), &add);
    for (feature, files) in &block.feature_files {
        for offer in of(files, &format!("{add} --with {feature}")) {
            if nodes
                .iter()
                .all(|have| have.contract.id != offer.contract.id)
            {
                nodes.push(offer);
            }
        }
    }
    nodes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_migration_says_which_tables_it_makes_and_whose_it_is() {
        let sql = "-- CREATE TABLE no (a int);\nCREATE TABLE IF NOT EXISTS \"orders\" (id int);\n\
                   create unlogged table public.marks(id int); CREATE INDEX i ON orders (id);";
        assert_eq!(tables_created(sql), ["orders", "marks"]);
        let block = |name| block_of(name).unwrap_or_default();
        assert_eq!(block("0002_blok_auth_3_1"), "@blok/auth");
        assert_eq!(block("0007_blok_auth_tenants_unique.sqlite"), "@blok/auth");
        assert_eq!(block("0003_blok_shop"), "");
        assert_eq!(block("0003_create_orders"), "");
    }
}
