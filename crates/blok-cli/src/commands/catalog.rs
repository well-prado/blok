//! `blokctl catalog search`, `blokctl add|upgrade|remove connector` and `blokctl add recipe`:
//! connectors and recipes from the BLOK catalog (`well-prado/blok-catalog`), ejected into the app
//! as code it owns, the way `add block` ejects a block: tracked in `blocks/<name>.block.json`,
//! upgraded by 3-way merge, pinned in `blok.lock`.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use blok_domain::{BlokError, ErrorCategory, NodeContract, worth};
use blok_registry::{
    BlockFile, BlockTemplate, BlokLockfile, LockedConnector, add_block, compute_digest,
    find_builtin_block, remove_block, upgrade_block,
};
use serde_json::{Map, Value, json};

use crate::commands::blueprint::block_adapter;
use crate::commands::marketplace::{cmd_add_block_with, enable_block_runtime};
use crate::commands::route_access::{name_rule, routes_to_name};
use crate::project::{load_project_units, write_dynamic_workflow_schema};

/// Where the catalog comes from when neither `--from` nor `BLOK_CATALOG` says.
pub const DEFAULT_CATALOG: &str = "https://github.com/well-prado/blok-catalog";
/// The adapter a connector's files are kept under in `blok.lock`.
const ADAPTER: &str = "bun";

pub(crate) fn fail(code: &str, message: String, category: ErrorCategory) -> BlokError {
    BlokError::new(code, message, "cli.catalog", category)
}

/// A clone in the temporary folder, deleted once nothing reads it (BLOK-595).
pub(crate) struct Cloned(PathBuf);

impl Drop for Cloned {
    fn drop(&mut self) {
        let _left = std::fs::remove_dir_all(&self.0);
    }
}

/// A catalog checked out on disk and its `index.json` entries.
pub(crate) struct Catalog {
    pub(crate) root: PathBuf,
    /// `root` when it was cloned for this command. A folder somebody named is never deleted.
    cloned: Option<Cloned>,
    pub(crate) source: String,
    pub(crate) connectors: Vec<Value>,
    /// Workflows, queries and migrations that compose connectors and blocks into a feature.
    pub(crate) recipes: Vec<Value>,
    /// Nodes published one by one (`blokctl node publish`), each in `nodes/<family>/<name>/`.
    pub(crate) nodes: Vec<Value>,
    /// Whole systems: `blueprint.json` and the files it adds (`blokctl new <app> --blueprint`).
    pub(crate) blueprints: Vec<Value>,
}

impl Catalog {
    /// `from`, else `BLOK_CATALOG`, else the official repo: a folder is read in place, anything
    /// else is cloned with git (at `tag` when given).
    pub(crate) fn open(from: Option<&str>, tag: Option<&str>) -> Result<Self, BlokError> {
        let source = from
            .map(str::to_owned)
            .or_else(|| std::env::var("BLOK_CATALOG").ok())
            .unwrap_or_else(|| DEFAULT_CATALOG.to_owned());
        let cloned = if Path::new(&source).is_dir() {
            None
        } else {
            Some(clone(&source, tag)?)
        };
        let root = cloned
            .as_ref()
            .map_or_else(|| PathBuf::from(&source), |cloned| cloned.0.clone());
        let unreadable = |why: String| {
            let msg = format!("{source} is not a BLOK catalog: {why}");
            fail("catalog_unreadable", msg, ErrorCategory::Configuration)
        };
        let text = std::fs::read_to_string(root.join("index.json"))
            .map_err(|e| unreadable(format!("no index.json ({e})")))?;
        let index: Value =
            serde_json::from_str(&text).map_err(|e| unreadable(format!("index.json: {e}")))?;
        let list = |key: &str| {
            let entries = index.get(key).and_then(Value::as_array);
            entries.cloned().unwrap_or_default()
        };
        Ok(Self {
            root,
            cloned,
            source,
            connectors: list("connectors"),
            recipes: list("recipes"),
            nodes: list("nodes"),
            blueprints: list("blueprints"),
        })
    }

    /// A connector's own `connector.json`.
    pub(crate) fn connector(&self, name: &str) -> Result<Value, BlokError> {
        let path = self.root.join(text(self.find(name)?, "path"));
        let unreadable = |why: String| {
            let msg = format!("{}: {why}", path.display());
            fail("catalog_unreadable", msg, ErrorCategory::Configuration)
        };
        let raw = std::fs::read_to_string(path.join("connector.json"))
            .map_err(|e| unreadable(e.to_string()))?;
        serde_json::from_str(&raw).map_err(|e| unreadable(e.to_string()))
    }

    /// What `blok.lock` keeps of the connections of `entry`, a node of connector `name` or that
    /// connector: what to fill in and, when the connector says it, how to test one.
    pub(crate) fn about(&self, name: &str, entry: &Value) -> Option<Value> {
        let connections = entry.get("connections")?;
        if connections.as_object().is_none_or(Map::is_empty) {
            return None;
        }
        let mut about = json!({ "connections": connections });
        let own = self.connector(name).ok();
        if let Some(test) = own.as_ref().and_then(|own| own.get("test")) {
            about["test"] = test.clone();
        }
        Some(about)
    }

    fn find(&self, name: &str) -> Result<&Value, BlokError> {
        self.find_in(&self.connectors, "connector", name)
    }

    fn find_in<'a>(
        &'a self,
        entries: &'a [Value],
        kind: &str,
        name: &str,
    ) -> Result<&'a Value, BlokError> {
        if let Some(entry) = entries.iter().find(|c| text(c, "name") == name) {
            return Ok(entry);
        }
        let names: Vec<&str> = entries.iter().map(|c| text(c, "name")).collect();
        Err(fail(
            &format!("{kind}_not_found"),
            format!(
                "There is no {kind} \"{name}\" in {}. Search with `blokctl catalog search <words>`; it has: {}.",
                self.source,
                names.join(", ")
            ),
            ErrorCategory::NotFound,
        ))
    }

    /// The connector's `nodes/` folder as the files to eject, at the version asked for.
    fn template(&self, entry: &Value, version: Option<&str>) -> Result<BlockTemplate, BlokError> {
        let dir = self.at_version(entry, version, "connector")?;
        let mut files = Vec::new();
        collect(&dir.join("nodes"), &dir, &mut files)?;
        files.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
        let runtimes = super::node_catalog::runtimes(entry, &files);
        Ok(block_template(entry, text(entry, "name"), files, runtimes))
    }

    /// A recipe's app files (`workflows/`, `queries/`, `migrations/`, `templates/`); its
    /// migrations take the numbers after the app's own, so they run after them.
    fn recipe_template(
        &self,
        entry: &Value,
        version: Option<&str>,
        project_dir: &Path,
    ) -> Result<BlockTemplate, BlokError> {
        let dir = self.at_version(entry, version, "recipe")?;
        let mut files = Vec::new();
        for part in ["workflows", "queries", "migrations", "templates"] {
            if dir.join(part).is_dir() {
                collect(&dir.join(part), &dir, &mut files)?;
            }
        }
        files.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
        let mut next = crate::commands::migrate::load(project_dir)?
            .last()
            .map_or(1, |m| m.version + 1);
        for file in &mut files {
            if let Some(name) = file.relative_path.strip_prefix("migrations/") {
                file.relative_path = format!("migrations/{next:04}_{name}");
                next += 1;
            }
        }
        let slug = format!("recipe-{}", text(entry, "name"));
        Ok(block_template(entry, &slug, files, Vec::new()))
    }

    /// The entry's folder, when the catalog has the version asked for.
    fn at_version(
        &self,
        entry: &Value,
        version: Option<&str>,
        kind: &str,
    ) -> Result<PathBuf, BlokError> {
        let (name, have) = (text(entry, "name"), text(entry, "version"));
        if let Some(want) = version.filter(|v| *v != have) {
            return Err(fail(
                &format!("{kind}_version_not_found"),
                format!("{} has {name}@{have}, not {name}@{want}.", self.source),
                ErrorCategory::NotFound,
            ));
        }
        Ok(self.root.join(text(entry, "path")))
    }
}

fn block_template(
    entry: &Value,
    slug: &str,
    files: Vec<BlockFile>,
    required_runtimes: Vec<String>,
) -> BlockTemplate {
    BlockTemplate {
        name: text(entry, "name").to_owned(),
        slug: slug.to_owned(),
        version: text(entry, "version").to_owned(),
        description: text(entry, "description").to_owned(),
        supported_adapters: vec![ADAPTER.to_owned()],
        required_runtimes,
        files,
        adapter_files: BTreeMap::new(),
        feature_files: BTreeMap::new(),
    }
}

pub(crate) fn strings<'a>(entry: &'a Value, key: &str) -> impl Iterator<Item = &'a str> {
    let items = entry.get(key).and_then(Value::as_array);
    items.into_iter().flatten().filter_map(Value::as_str)
}

pub(crate) fn text<'a>(entry: &'a Value, key: &str) -> &'a str {
    entry.get(key).and_then(Value::as_str).unwrap_or("")
}

fn clone(url: &str, tag: Option<&str>) -> Result<Cloned, BlokError> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dest = std::env::temp_dir().join(format!("blok-catalog-{}-{nanos}", std::process::id()));
    let mut git = std::process::Command::new("git");
    git.args(["clone", "--quiet", "--depth", "1"]);
    if let Some(tag) = tag {
        git.args(["--branch", tag]);
    }
    // `blokctl mcp` speaks its protocol on this process's own stdin.
    git.stdin(std::process::Stdio::null());
    git.arg(url).arg(&dest);
    let cloned = Cloned(dest);
    if !git.status().is_ok_and(|s| s.success()) {
        let at = tag.map(|t| format!(" at tag {t}")).unwrap_or_default();
        return Err(fail(
            "catalog_unreachable",
            format!(
                "Could not fetch the catalog from {url}{at}. Pass --from <a catalog folder or git URL>."
            ),
            ErrorCategory::Dependency,
        ));
    }
    Ok(cloned)
}

/// Every file under `dir`, named by its path from `base` with `/`.
pub(crate) fn collect(
    dir: &Path,
    base: &Path,
    files: &mut Vec<BlockFile>,
) -> Result<(), BlokError> {
    let io = |e: std::io::Error| {
        let msg = format!("Could not read {}: {e}", dir.display());
        fail("catalog_unreadable", msg, ErrorCategory::Configuration)
    };
    for item in std::fs::read_dir(dir).map_err(io)? {
        let path = item.map_err(io)?.path();
        if path.is_dir() {
            collect(&path, base, files)?;
            continue;
        }
        let rel = path.strip_prefix(base).unwrap_or(&path);
        let relative_path = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        let content = std::fs::read_to_string(&path).map_err(io)?;
        files.push(BlockFile {
            relative_path,
            content,
        });
    }
    Ok(())
}

/// `blokctl catalog search [words..]`: connectors and recipes whose name, keywords, description
/// or nodes hold every word, best first; no words lists them all.
pub fn cmd_catalog_search(words: &[String], from: Option<&str>) -> Result<String, BlokError> {
    let catalog = Catalog::open(from, None)?;
    let words: Vec<String> = words.iter().map(|w| w.to_lowercase()).collect();
    let mut hits: Vec<(usize, &Value)> = catalog
        .connectors
        .iter()
        .chain(&catalog.recipes)
        .chain(&catalog.nodes)
        .filter_map(|c| score(c, &words).map(|s| (s, c)))
        .collect();
    hits.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| text(a.1, "name").cmp(text(b.1, "name")))
    });
    if hits.is_empty() {
        return Ok(format!(
            "Nothing in {} matches \"{}\".\n",
            catalog.source,
            words.join(" ")
        ));
    }
    let mut out = String::new();
    for (_, c) in hits {
        if c.get("contract").is_some() {
            node_line(c, &mut out);
            continue;
        }
        if c.get("nodes").is_none() {
            recipe_line(c, &mut out);
            continue;
        }
        let _ = writeln!(
            out,
            "{}@{}  [{}]  {}",
            text(c, "name"),
            text(c, "version"),
            text(c, "category"),
            text(c, "description")
        );
        for node in c
            .get("nodes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let about = text(node, "description").split(". ").next().unwrap_or("");
            let _ = writeln!(out, "    {}  {about}", text(node, "id"));
        }
    }
    out.push_str(
        "Add one with `blokctl add connector <name>`, `blokctl add recipe <name>` or `blokctl node add <id>`.\n",
    );
    Ok(out)
}

/// A recipe and what it needs, in `catalog search`.
fn recipe_line(c: &Value, out: &mut String) {
    let needs: Vec<&str> = strings(c, "connectors")
        .chain(strings(c, "blocks"))
        .collect();
    let _ = writeln!(
        out,
        "recipe {}@{}  {}\n    needs: {}",
        text(c, "name"),
        text(c, "version"),
        text(c, "description"),
        if needs.is_empty() {
            "nothing".to_owned()
        } else {
            needs.join(", ")
        }
    );
}

/// A node published alone, in `catalog search`.
fn node_line(entry: &Value, out: &mut String) {
    let (id, version) = (text(entry, "id"), text(entry, "version"));
    let _ = writeln!(out, "node {id}  v{version}  {}", text(entry, "description"));
}

/// How well `entry` matches: none unless every word is found; a name counts most.
fn score(entry: &Value, words: &[String]) -> Option<usize> {
    let name = text(entry, "name").to_lowercase();
    let keywords: Vec<String> = entry
        .get("keywords")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_lowercase)
        .collect();
    let rest = format!(
        "{} {} {}",
        text(entry, "description"),
        text(entry, "category"),
        entry.get("nodes").map(Value::to_string).unwrap_or_default()
    )
    .to_lowercase();
    words.iter().try_fold(1, |total, word| {
        let filed = keywords.iter().filter_map(|k| worth(2, k, word)).max();
        let points = worth(3, &name, word).max(filed).max(worth(1, &rest, word));
        Some(total + points?)
    })
}

/// `telegram` or `telegram@0.1.0`.
pub(crate) fn split_spec(spec: &str) -> (&str, Option<&str>) {
    match spec.split_once('@') {
        Some((name, version)) if !name.is_empty() => (name, Some(version)),
        _ => (spec, None),
    }
}

/// `blokctl add connector <name>[@version]`: ejects its nodes, pins it in `blok.lock` and adds
/// its packages to the app's `package.json`.
pub fn cmd_add_connector(
    project_dir: &Path,
    spec: &str,
    from: Option<&str>,
    force: bool,
) -> Result<String, BlokError> {
    let (name, version) = split_spec(spec);
    let catalog = Catalog::open(from, version.map(|v| format!("{name}@{v}")).as_deref())?;
    add_connector(&catalog, project_dir, name, version, force)
}

fn add_connector(
    catalog: &Catalog,
    project_dir: &Path,
    name: &str,
    version: Option<&str>,
    force: bool,
) -> Result<String, BlokError> {
    let entry = catalog.find(name)?;
    let template = catalog.template(entry, version)?;
    let report = add_block(project_dir, &template, ADAPTER, force)?;
    let mut out = format!(
        "Added {}@{} from {}: {} file(s) in nodes/, tracked in {}.\n",
        template.name,
        template.version,
        catalog.source,
        report.written_files.len(),
        report.manifest_path.display()
    );
    finish(project_dir, &template, catalog, entry, &mut out)?;
    Ok(out)
}

/// `blokctl add recipe <name>[@version]`: adds the official blocks and catalog connectors it
/// needs (those the app lacks), then ejects its workflows, queries and migrations.
pub fn cmd_add_recipe(
    project_dir: &Path,
    spec: &str,
    from: Option<&str>,
    access: Option<&str>,
    force: bool,
) -> Result<String, BlokError> {
    let (name, version) = split_spec(spec);
    let catalog = Catalog::open(from, version.map(|v| format!("{name}@{v}")).as_deref())?;
    let entry = catalog.find_in(&catalog.recipes, "recipe", name)?;
    let added = |slug: &str| {
        project_dir
            .join(format!("blocks/{slug}.block.json"))
            .exists()
    };
    let command = format!("blokctl add recipe {spec}");
    let blocks: Vec<(&str, String)> = strings(entry, "blocks")
        .filter(|block| !added(block.rsplit('/').next().unwrap_or(block)))
        .map(block_adapter)
        .collect();
    // Before anything is written: the routes of the recipe and of the blocks it brings.
    let mut brings = catalog.recipe_template(entry, version, project_dir)?.files;
    for (block, adapter) in &blocks {
        let template = find_builtin_block(block);
        brings.extend(template.map_or_else(Vec::new, |block| block.files_for(adapter)));
    }
    routes_to_name(project_dir, &brings, access, &command)?;
    let mut out = String::new();
    for (block, adapter) in blocks {
        out.push_str(&cmd_add_block_with(
            project_dir,
            block,
            &adapter,
            &[],
            access,
            false,
        )?);
    }
    for connector in strings(entry, "connectors") {
        if !added(connector) {
            out.push_str(&add_connector(
                &catalog,
                project_dir,
                connector,
                None,
                false,
            )?);
        }
    }
    let template = catalog.recipe_template(entry, version, project_dir)?;
    let files = template.files_for(ADAPTER);
    let routes = routes_to_name(project_dir, &files, access, &command)?;
    let report = add_block(project_dir, &template, ADAPTER, force)?;
    let named = name_rule(project_dir, &routes, access)?;
    let _ = writeln!(
        out,
        "Added recipe {name}@{} from {}: {} file(s), tracked in {}.",
        template.version,
        catalog.source,
        report.written_files.len(),
        report.manifest_path.display()
    );
    out.push_str(&named);
    lock(project_dir, &template, &catalog.source, Kind::Recipe, None)?;
    let loaded = load_project_units(project_dir)?;
    let _ = write_dynamic_workflow_schema(project_dir, &loaded.contracts);
    for step in strings(entry, "setup") {
        let _ = writeln!(out, "Next: {step}");
    }
    Ok(out)
}

/// `blokctl upgrade connector <name>[@version]`: brings in the catalog's version, keeping the
/// app's edits (3-way merge; a conflict is left marked in the file).
pub fn cmd_upgrade_connector(
    project_dir: &Path,
    spec: &str,
    from: Option<&str>,
) -> Result<String, BlokError> {
    let (name, version) = split_spec(spec);
    let catalog = Catalog::open(from, version.map(|v| format!("{name}@{v}")).as_deref())?;
    upgrade_from(project_dir, &catalog, name, version)
}

fn upgrade_from(
    project_dir: &Path,
    catalog: &Catalog,
    name: &str,
    version: Option<&str>,
) -> Result<String, BlokError> {
    let entry = catalog.find(name)?;
    let template = catalog.template(entry, version)?;
    let report = upgrade_block(project_dir, name, &template)?;
    let mut out = report.summary(name);
    finish(project_dir, &template, catalog, entry, &mut out)?;
    Ok(out)
}

/// `blokctl upgrade`: every connector pinned in `blok.lock` to the catalog's version (only
/// reported without `apply`). The catalog is fetched once; a connector it lacks is named.
pub(crate) fn upgrade_connectors(
    project_dir: &Path,
    from: Option<&str>,
    apply: bool,
) -> Result<String, BlokError> {
    let lock = BlokLockfile::load_or_default(&project_dir.join("blok.lock"))?;
    if lock.connectors.is_empty() {
        return Ok(String::new());
    }
    let catalog = Catalog::open(from, None)?;
    let mut out = String::new();
    for (name, locked) in &lock.connectors {
        let Ok(entry) = catalog.find(name) else {
            let _ = writeln!(
                out,
                "  {name}: not in {} any more; left as is",
                catalog.source
            );
            continue;
        };
        let latest = text(entry, "version");
        if latest == locked.version {
            if apply && locked.about.is_none() {
                keep_about(project_dir, name, catalog.about(name, entry))?;
            }
            let _ = writeln!(out, "  {name} {latest}: up to date");
        } else if apply {
            let done = upgrade_from(project_dir, &catalog, name, None)?;
            for line in done.lines() {
                let _ = writeln!(out, "  {line}");
            }
        } else {
            let _ = writeln!(out, "  {name}: {} -> {latest}", locked.version);
        }
    }
    Ok(out)
}

/// Fills what `blok.lock` lacks of a connector pinned before it kept what the catalog says.
fn keep_about(project_dir: &Path, name: &str, about: Option<Value>) -> Result<(), BlokError> {
    let path = project_dir.join("blok.lock");
    let mut lock = BlokLockfile::load_or_default(&path)?;
    if let Some(locked) = lock.connectors.get_mut(name) {
        locked.about = about;
    }
    lock.save(&path)
}

/// `blokctl remove connector <name>`: removes the files the app has not edited.
pub fn cmd_remove_connector(
    project_dir: &Path,
    name: &str,
    force: bool,
) -> Result<String, BlokError> {
    let report = remove_block(project_dir, name, force)?;
    let lock_path = project_dir.join("blok.lock");
    let mut lock = BlokLockfile::load_or_default(&lock_path)?;
    if lock.connectors.remove(name).is_some() {
        lock.save(&lock_path)?;
    }
    Ok(format!(
        "Removed {name}: {} file(s); kept {} you edited (--force removes them too).\n",
        report.removed_files.len(),
        report.kept_modified.len()
    ))
}

/// After add or upgrade: the lock, the packages, the runtime, the schema and what to bind.
fn finish(
    project_dir: &Path,
    template: &BlockTemplate,
    catalog: &Catalog,
    entry: &Value,
    out: &mut String,
) -> Result<(), BlokError> {
    let about = catalog.about(text(entry, "name"), entry);
    lock(
        project_dir,
        template,
        &catalog.source,
        Kind::Connector,
        about,
    )?;
    let packages = add_packages(project_dir, entry)?;
    if !packages.is_empty() {
        let _ = writeln!(
            out,
            "Added {} to package.json: run `bun install`.",
            packages.join(", ")
        );
    }
    if let Some(runtime) = enable_block_runtime(project_dir, &template.required_runtimes) {
        let _ = writeln!(
            out,
            "Enabled {runtime} in blok.json: the connector runs on it."
        );
    }
    let loaded = load_project_units(project_dir)?;
    let _ = write_dynamic_workflow_schema(project_dir, &loaded.contracts);
    explain_connections(entry, &loaded.contracts, out);
    Ok(())
}

#[derive(Clone, Copy)]
pub(crate) enum Kind {
    Connector,
    Recipe,
    Node,
}

pub(crate) fn lock(
    project_dir: &Path,
    template: &BlockTemplate,
    source: &str,
    kind: Kind,
    about: Option<Value>,
) -> Result<(), BlokError> {
    let mut bytes = Vec::new();
    for file in &template.files {
        bytes.extend_from_slice(file.relative_path.as_bytes());
        bytes.push(0);
        bytes.extend_from_slice(file.content.as_bytes());
        bytes.push(0);
    }
    let lock_path = project_dir.join("blok.lock");
    let mut lock = BlokLockfile::load_or_default(&lock_path)?;
    let pinned = match kind {
        Kind::Connector => &mut lock.connectors,
        Kind::Recipe => &mut lock.recipes,
        Kind::Node => &mut lock.nodes,
    };
    pinned.insert(
        template.name.clone(),
        LockedConnector {
            version: template.version.clone(),
            source: source.to_owned(),
            integrity: compute_digest(&bytes),
            about,
        },
    );
    lock.save(&lock_path)
}

/// The connector's packages into the app's `package.json`; a package the app already pins keeps
/// its version.
pub(crate) fn add_packages(project_dir: &Path, entry: &Value) -> Result<Vec<String>, BlokError> {
    let wanted = entry.get("dependencies").and_then(Value::as_object);
    let Some(wanted) = wanted.filter(|w| !w.is_empty()) else {
        return Ok(Vec::new());
    };
    let path = project_dir.join("package.json");
    let old = std::fs::read_to_string(&path).ok();
    let mut package: Map<String, Value> = match &old {
        Some(text) => serde_json::from_str(text).map_err(|e| {
            let msg = format!(
                "package.json is not JSON ({e}); add {} yourself.",
                wanted.keys().cloned().collect::<Vec<_>>().join(", ")
            );
            fail("package_json_invalid", msg, ErrorCategory::Configuration)
        })?,
        None => {
            serde_json::from_str(r#"{ "private": true, "type": "module" }"#).unwrap_or_default()
        }
    };
    let deps = package
        .entry("dependencies")
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(deps) = deps.as_object_mut() else {
        let msg = "package.json's dependencies is not an object.".to_owned();
        return Err(fail(
            "package_json_invalid",
            msg,
            ErrorCategory::Configuration,
        ));
    };
    let mut added = Vec::new();
    for (name, version) in wanted {
        if !deps.contains_key(name) {
            deps.insert(name.clone(), version.clone());
            added.push(format!("{name}@{}", version.as_str().unwrap_or("*")));
        }
    }
    let text = serde_json::to_string_pretty(&package)
        .and_then(|new| match &old {
            Some(old) => crate::json_merge::merge(old, &new),
            None => Ok(format!("{new}\n")),
        })
        .map_err(|e| BlokError::unexpected(e.to_string(), "cli.catalog"))?;
    std::fs::write(&path, text).map_err(|e| {
        fail(
            "package_json_unwritable",
            format!("Could not write package.json: {e}"),
            ErrorCategory::Internal,
        )
    })?;
    Ok(added)
}

/// How to give the connector its secrets: one connection per handle, bound in the step. One that
/// every node added leaves optional is said to be, since the nodes work without it.
pub(crate) fn explain_connections(
    entry: &Value,
    contracts: &BTreeMap<String, NodeContract>,
    out: &mut String,
) {
    let Some(connections) = entry.get("connections").and_then(Value::as_object) else {
        return;
    };
    for (handle, conn) in connections {
        let fields: Vec<String> = conn
            .get("fields")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .filter(|(_, about)| !about.as_str().unwrap_or("").starts_with("Optional"))
            .map(|(field, _)| format!("--field {field}=..."))
            .collect();
        let mut asks = contracts.values().filter_map(|c| c.connections.get(handle));
        let optional = asks.clone().next().is_some() && asks.all(|needs| needs.optional);
        let _ = writeln!(
            out,
            "Connection \"{handle}\"{}: blokctl connection add {} --name {handle} {}\n  then bind it in the step: \"connect\": {{ \"{handle}\": \"{handle}\" }}",
            if optional {
                " (optional: it works without one)"
            } else {
                ""
            },
            text(conn, "provider"),
            fields.join(" ")
        );
    }
}

/// A catalog blueprint: its `blueprint.json` text, its `files/` folder when it has one, and where
/// it came from.
pub(crate) struct CatalogBlueprint {
    pub text: String,
    pub files: Option<PathBuf>,
    pub source: String,
    /// Holds the clone `files` is in until the blueprint was read.
    pub cloned: Option<Cloned>,
}

/// The catalog's blueprints (`index.json` `blueprints`) and where they came from.
pub(crate) fn catalog_blueprints(from: Option<&str>) -> Result<(Vec<Value>, String), BlokError> {
    let catalog = Catalog::open(from, None)?;
    Ok((catalog.blueprints, catalog.source))
}

/// `name` or `name@version` from the catalog.
pub(crate) fn catalog_blueprint(
    from: Option<&str>,
    spec: &str,
) -> Result<CatalogBlueprint, BlokError> {
    let (name, version) = split_spec(spec);
    let catalog = Catalog::open(from, version.map(|v| format!("{name}@{v}")).as_deref())?;
    let entry = catalog.find_in(&catalog.blueprints, "blueprint", name)?;
    let dir = catalog.at_version(entry, version, "blueprint")?;
    let text = std::fs::read_to_string(dir.join("blueprint.json")).map_err(|e| {
        let msg = format!("{} has no {name}/blueprint.json ({e})", catalog.source);
        fail("catalog_unreadable", msg, ErrorCategory::Configuration)
    })?;
    let files = Some(dir.join("files")).filter(|f| f.is_dir());
    Ok(CatalogBlueprint {
        text,
        files,
        source: catalog.source,
        cloned: catalog.cloned,
    })
}
