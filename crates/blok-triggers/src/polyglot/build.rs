//! Content-hashed build cache shared by the compiled polyglot workers.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use blok_domain::{BlokError, ErrorCategory};
use sha2::{Digest, Sha256};
use tokio::process::Command;

use super::deps::Plan;
use super::{PolyHandler, PolyLang};

/// Fingerprint of the last successful build, next to its artifact.
pub(super) const HASH_FILE: &str = ".blok-hash";
const MAX_LOG_LINES: usize = 60;

/// Generated source tree for one worker build: files to write, relative to the build dir.
#[derive(Debug, Default)]
pub(super) struct Tree {
    pub files: Vec<(String, String)>,
    /// `(generated relative path, original handler path)` used to point build errors at user files.
    pub origins: Vec<(String, PathBuf)>,
    /// User files the build reads by their own path, so they are not in `files` (Rust, Dart).
    pub read: BTreeSet<PathBuf>,
}

impl Tree {
    pub fn file(&mut self, rel: impl Into<String>, contents: impl Into<String>) {
        self.files.push((rel.into(), contents.into()));
    }

    pub fn handler_copy(&mut self, rel: impl Into<String>, contents: String, origin: &Path) {
        let rel = rel.into();
        self.origins.push((rel.clone(), origin.to_path_buf()));
        self.files.push((rel, contents));
    }
}

pub(super) fn error(lang: PolyLang, code: &str, message: impl Into<String>) -> BlokError {
    BlokError::new(
        code,
        message,
        lang.runtime_id(),
        ErrorCategory::Configuration,
    )
}

pub(super) fn read_handler(handler: &PolyHandler) -> Result<String, BlokError> {
    std::fs::read_to_string(&handler.path).map_err(|e| {
        error(
            handler.lang,
            "invalid_handler",
            format!("Cannot read handler {}: {e}", handler.path.display()),
        )
    })
}

pub(super) fn path_str(lang: PolyLang, path: &Path) -> Result<String, BlokError> {
    path.to_str().map(str::to_owned).ok_or_else(|| {
        error(
            lang,
            "invalid_handler",
            format!("Non-UTF8 handler path {}", path.display()),
        )
    })
}

/// Double-quoted string literal valid in Go, Rust, Swift, Java, C# (JSON escaping rules).
pub(super) fn quoted(raw: &str) -> String {
    serde_json::Value::String(raw.to_owned()).to_string()
}

/// Same as [`quoted`] for languages that interpolate `$` inside strings (Kotlin, Dart).
pub(super) fn quoted_no_interp(raw: &str) -> String {
    quoted(raw).replace('$', "\\$")
}

/// Fingerprint of everything that shapes a worker build: language, every generated file, and
/// every handler's path and contents (Rust includes handlers by path, so the tree alone is not enough),
/// and the files beside them it reads by path.
pub(super) fn fingerprint(
    lang: PolyLang,
    tree: &Tree,
    handlers: &[&PolyHandler],
) -> Result<String, BlokError> {
    let mut hasher = Sha256::new();
    hasher.update(lang.slug().as_bytes());
    for (rel, contents) in &tree.files {
        hasher.update([0u8]);
        hasher.update(rel.as_bytes());
        hasher.update([1u8]);
        hasher.update(contents.as_bytes());
    }
    for handler in handlers {
        hasher.update([2u8]);
        hasher.update(path_str(lang, &handler.path)?.as_bytes());
        hasher.update([3u8]);
        hasher.update(read_handler(handler)?.as_bytes());
    }
    for path in &tree.read {
        hasher.update([4u8]);
        hasher.update(path.as_os_str().as_encoded_bytes());
        hasher.update([5u8]);
        hasher.update(std::fs::read(path).unwrap_or_default());
    }
    Ok(hex(&hasher.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::with_capacity(64), |mut hex, b| {
        let _ = write!(hex, "{b:02x}");
        hex
    })
}

/// Build directory of one content-addressed generation (`<build_dir>/gen-<fingerprint>`), for
/// workers that read their build output while they run (the JVM loads classes lazily): a failed
/// build then never touches the files the running workers use.
pub(super) fn generation_dir(
    lang: PolyLang,
    build_dir: &Path,
    tree: &Tree,
    handlers: &[&PolyHandler],
) -> Result<PathBuf, BlokError> {
    let hash = fingerprint(lang, tree, handlers)?;
    let short = hash.get(..16).unwrap_or(&hash);
    Ok(build_dir.join(format!("gen-{short}")))
}

/// Deletes everything in `build_dir` except the generation `keep` and the newest other finished
/// one, which requests still running on the previous workers may read.
pub(super) fn prune_generations(build_dir: &Path, keep: &Path) {
    let Ok(entries) = std::fs::read_dir(build_dir) else {
        return;
    };
    let mut finished = Vec::new();
    let mut doomed = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path == keep {
            continue;
        }
        match std::fs::metadata(path.join(HASH_FILE)).and_then(|m| m.modified()) {
            Ok(built_at) => finished.push((built_at, path)),
            Err(_) => doomed.push(path),
        }
    }
    finished.sort();
    finished.pop();
    doomed.extend(finished.into_iter().map(|(_, path)| path));
    for path in doomed {
        let _ = if path.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
    }
}

/// True when the last successful build used exactly this fingerprint and its artifact still exists.
pub(super) fn is_fresh(build_dir: &Path, hash: &str, artifact: &Path) -> bool {
    artifact.exists()
        && std::fs::read_to_string(build_dir.join(HASH_FILE)).is_ok_and(|stored| stored == hash)
}

pub(super) fn mark_fresh(lang: PolyLang, build_dir: &Path, hash: &str) -> Result<(), BlokError> {
    std::fs::write(build_dir.join(HASH_FILE), hash)
        .map_err(|e| error(lang, "node_build_failed", format!("write build hash: {e}")))
}

/// Writes `tree` under `build_dir`, first deleting the generated `clean` subdirectories so a removed
/// handler never lingers in the next build. Toolchain caches (`target/`, `.build/`) are kept.
pub(super) fn write_tree(
    lang: PolyLang,
    build_dir: &Path,
    clean: &[&str],
    tree: &Tree,
) -> Result<(), BlokError> {
    let io_err =
        |what: &str, e: std::io::Error| error(lang, "node_build_failed", format!("{what}: {e}"));
    for dir in clean {
        let target = build_dir.join(dir);
        if target.exists() {
            std::fs::remove_dir_all(&target).map_err(|e| io_err("clean build dir", e))?;
        }
    }
    for (rel, contents) in &tree.files {
        let dest = build_dir.join(rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|e| io_err("create build dir", e))?;
        }
        std::fs::write(&dest, contents).map_err(|e| io_err("write build file", e))?;
    }
    Ok(())
}

/// Runs one build step inside `build_dir`. A missing toolchain is `missing_host_runtime`; a failed
/// compile is `node_build_failed` with the tail of the compiler output, rewritten to user paths.
pub(super) async fn run(
    lang: PolyLang,
    build_dir: &Path,
    tree: &Tree,
    program: &str,
    args: &[&str],
) -> Result<String, BlokError> {
    run_env(lang, build_dir, tree, (program, args), &[]).await
}

/// [`run`] with extra environment variables (the package cache of a language with packages).
pub(super) async fn run_env(
    lang: PolyLang,
    build_dir: &Path,
    tree: &Tree,
    (program, args): (&str, &[&str]),
    env: &[(String, String)],
) -> Result<String, BlokError> {
    let mut command = Command::new(program);
    crate::local_worker::speak_utf8(&mut command);
    let output = command
        .args(args)
        .envs(env.iter().map(|(k, v)| (k, v)))
        .current_dir(build_dir)
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| {
            error(
                lang,
                "missing_host_runtime",
                format!(
                    "Cannot run `{program}` to build {} nodes: {e}. Install it and make sure it is on PATH.",
                    lang.slug()
                ),
            )
        })?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if output.status.success() {
        return Ok(stdout);
    }
    let mut log = format!("{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
    for (rel, origin) in &tree.origins {
        log = log.replace(
            &build_dir.join(rel).display().to_string(),
            &origin.display().to_string(),
        );
        log = log.replace(rel.as_str(), &origin.display().to_string());
    }
    let lines: Vec<&str> = log.lines().filter(|l| !l.trim().is_empty()).collect();
    let tail = lines[lines.len().saturating_sub(MAX_LOG_LINES)..].join("\n");
    Err(error(
        lang,
        "node_build_failed",
        format!(
            "Building the {} worker failed (`{program} {}` in {}):\n{tail}",
            lang.slug(),
            args.join(" "),
            build_dir.display()
        ),
    ))
}

/// One toolchain invocation of a worker build.
#[derive(Debug, Clone)]
pub(super) struct Step {
    pub program: String,
    pub args: Vec<String>,
}

impl Step {
    pub fn new<I, S>(program: String, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            program,
            args: args.into_iter().map(Into::into).collect(),
        }
    }
}

/// A compiled worker: where it is built, which generated subdirectories are owned by the generator,
/// and the file whose presence proves the last build finished.
#[derive(Debug)]
pub(super) struct Job<'a> {
    pub lang: PolyLang,
    pub build_dir: &'a Path,
    pub clean: &'a [&'a str],
    pub artifact: PathBuf,
}

impl Job<'_> {
    /// Builds `tree` with `steps` unless the cached build already matches its fingerprint.
    pub async fn ensure(
        &self,
        tree: &Tree,
        handlers: &[&PolyHandler],
        steps: &[Step],
    ) -> Result<(), BlokError> {
        let packages = Plan::for_build(self.lang, self.build_dir, handlers).await?;
        let mut hash = fingerprint(self.lang, tree, handlers)?;
        if let Some(plan) = &packages {
            hash = hex(&Sha256::digest(format!("{hash}+{}", plan.digest)));
        }
        if is_fresh(self.build_dir, &hash, &self.artifact) {
            return Ok(());
        }
        write_tree(self.lang, self.build_dir, self.clean, tree)?;
        let env = match &packages {
            Some(plan) => {
                plan.apply(self.build_dir).await?;
                plan.env()
            }
            None => Vec::new(),
        };
        for step in steps {
            let args: Vec<&str> = step.args.iter().map(String::as_str).collect();
            let command = (step.program.as_str(), args.as_slice());
            run_env(self.lang, self.build_dir, tree, command, &env).await?;
        }
        // `dart compile` writes into the file it is given, which the system refuses while a worker
        // runs it: it builds a file beside it, which takes its place.
        let next = self.artifact.with_added_extension("next");
        if next.exists() {
            std::fs::rename(&next, &self.artifact).map_err(|e| {
                let why = format!("move {}: {e}", next.display());
                error(self.lang, "node_build_failed", why)
            })?;
        }
        if !self.artifact.exists() {
            return Err(error(
                self.lang,
                "node_build_failed",
                format!(
                    "The {} build finished but {} was not produced.",
                    self.lang.slug(),
                    self.artifact.display()
                ),
            ));
        }
        mark_fresh(self.lang, self.build_dir, &hash)
    }

    /// Absolute path of a file inside the build directory, as a string.
    pub fn path(&self, rel: &str) -> Result<String, BlokError> {
        path_str(self.lang, &self.build_dir.join(rel))
    }
}
