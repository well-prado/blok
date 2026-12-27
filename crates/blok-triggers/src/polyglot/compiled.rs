//! Natively compiled polyglot workers (Go, Rust, Swift, C#): a generated program links every
//! handler of the language and dispatches by handler path.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use blok_domain::BlokError;

use super::build::{self, Job, Step, Tree, path_str, quoted, read_handler};
use super::deps::{self, Wanted};
use super::{PolyHandler, PolyLang, parts, set_package, tool, types};
use crate::local_worker::WorkerLaunch;

const GO_MAIN: &str = include_str!("shims/go_main.go");
/// The `blokworker/blok` package handlers import: `blok.Sql`, `blok.SqlBatch`, `blok.CtxOf`, `blok.NewError`.
const GO_BLOK: &str = include_str!("shims/go_blok.go");
const RUST_MAIN: &str = include_str!("shims/rust_main.rs");
const SWIFT_MAIN: &str = include_str!("shims/swift_main.swift");
/// The `Blok` module handlers import: `sql`, `sqlBatch`, `Ctx`, `BlokError`.
const SWIFT_BLOK: &str = include_str!("shims/swift_blok.swift");
const CSHARP_MAIN: &str = include_str!("shims/Program.cs");

pub(super) async fn go(
    build_dir: &Path,
    handlers: &[&PolyHandler],
) -> Result<WorkerLaunch, BlokError> {
    let lang = PolyLang::Go;
    let tree = go_tree(build_dir, handlers)?;
    let job = Job {
        lang,
        build_dir,
        clean: &["handlers"],
        artifact: build_dir.join("worker"),
    };
    let steps = [Step::new(tool("go"), ["build", "-o", "worker", "."])];
    job.ensure(&tree, handlers, &steps).await?;
    Ok(WorkerLaunch::new(
        lang.runtime_id(),
        job.path("worker")?,
        Vec::<String>::new(),
    ))
}

/// The generated Go worker: one package per handler, the `blok` package and `main.go`.
pub(super) fn go_tree(build_dir: &Path, handlers: &[&PolyHandler]) -> Result<Tree, BlokError> {
    let lang = PolyLang::Go;
    let mut tree = Tree::default();
    let mut imports = String::new();
    let mut registry = String::new();
    for (i, handler) in handlers.iter().enumerate() {
        let source = read_handler(handler)?;
        let package = format!("h{i}");
        let clause = format!("package {package}");
        let beside = parts::of(build_dir, handler)?;
        let rel = |stem: &str| format!("handlers/{package}/own_{stem}.go");
        parts::copy_into(&mut tree, &beside, rel, |src| set_package(src, &clause));
        if let Some(types) = types::for_build(handler, &parts::joined(&source, &beside)) {
            for (name, text) in types::type_files(lang, types, Some(&package)) {
                tree.file(format!("handlers/{package}/{name}"), text);
            }
        }
        tree.file(
            format!("handlers/{package}/blok_entry.go"),
            types::go_entry(&package),
        );
        let source = set_package(&source, &clause);
        tree.handler_copy(
            format!("handlers/{package}/handler.go"),
            source,
            &handler.path,
        );
        let _ = writeln!(imports, "\t{package} \"blokworker/handlers/{package}\"");
        let _ = writeln!(
            registry,
            "\t{}: {package}.BlokExecute,",
            quoted(&path_str(lang, &handler.path)?)
        );
    }
    tree.file("go.mod", super::deps::go::GO_MOD);
    tree.file("blok/blok.go", GO_BLOK);
    tree.file(
        "main.go",
        GO_MAIN
            .replace("//{{IMPORTS}}", &imports)
            .replace("//{{REGISTRY}}", &registry),
    );
    Ok(tree)
}

/// Handlers are spliced in with `include!` inside one module each, so compiler errors point at the
/// user's own file. Each module sees `crate::blok::*` (`NodeError`, `Value`, `json!`, serde's
/// `Deserialize` and `Serialize`, `sql`, `sql_rows`).
pub(super) async fn rust(
    build_dir: &Path,
    handlers: &[&PolyHandler],
) -> Result<WorkerLaunch, BlokError> {
    let lang = PolyLang::Rust;
    let mut modules = String::new();
    let mut registry = String::new();
    for (i, handler) in handlers.iter().enumerate() {
        let path = quoted(&path_str(lang, &handler.path)?);
        let _ = writeln!(
            modules,
            "#[allow(private_interfaces)]\nmod h{i} {{\n    #[allow(unused_imports)]\n    use crate::blok::*;\n    include!({path});\n    pub(super) fn blok_handler() -> crate::Handler {{\n        crate::handler(execute)\n    }}\n}}"
        );
        let _ = writeln!(registry, "    map.insert({path}, h{i}::blok_handler());");
    }
    let mut tree = Tree::default();
    tree.file(
        "Cargo.toml",
        super::deps::rust::manifest(&[])
            .map_err(|why| build::error(lang, "node_build_failed", why))?,
    );
    tree.file(
        "src/main.rs",
        RUST_MAIN
            .replace("//{{MODULES}}", &modules)
            .replace("//{{REGISTRY}}", &registry),
    );
    tree.read = parts::read_by_path(build_dir, lang, handlers);
    let job = Job {
        lang,
        build_dir,
        clean: &["src"],
        artifact: build_dir.join(super::RUST_WORKER),
    };
    // An explicit target dir: a CARGO_TARGET_DIR in the environment would put the fresh binary
    // elsewhere, and the launch would run a stale one (see deps::rust::manifest).
    let args = ["build", "--release", "--quiet", "--target-dir", "target"];
    let steps = [Step::new(tool("cargo"), args)];
    job.ensure(&tree, handlers, &steps).await?;
    Ok(WorkerLaunch::new(
        lang.runtime_id(),
        job.path(super::RUST_WORKER)?,
        Vec::<String>::new(),
    ))
}

/// The executable's target calls `execute`, so it has to be public.
fn public_execute(source: String) -> String {
    if source.contains("public func execute(") {
        source
    } else {
        source.replacen("func execute(", "public func execute(", 1)
    }
}

/// One `SwiftPM` target per handler (each file defines its own `execute`), each depending on the
/// `Blok` module (`import Blok`), plus the executable.
pub(super) async fn swift(
    build_dir: &Path,
    handlers: &[&PolyHandler],
) -> Result<WorkerLaunch, BlokError> {
    let lang = PolyLang::Swift;
    let (wanted, uses) = declared_packages(lang, handlers)?;
    let wanted = wanted.as_slice();
    let mut tree = Tree::default();
    let mut targets = String::new();
    let mut exe_deps = Vec::new();
    let mut imports = String::new();
    let mut registry = String::new();
    for (i, handler) in handlers.iter().enumerate() {
        let source = read_handler(handler)?;
        let beside = parts::of(build_dir, handler)?;
        let rel = |stem: &str| format!("Handlers/H{i}/Own_{stem}.swift");
        parts::copy_into(&mut tree, &beside, rel, str::to_owned);
        if let Some(types) = types::for_build(handler, &parts::joined(&source, &beside)) {
            for (name, text) in types::type_files(lang, types, None) {
                tree.file(format!("Handlers/H{i}/{name}"), text);
            }
        }
        let rel = format!("Handlers/H{i}/Handler.swift");
        tree.handler_copy(rel, public_execute(source), &handler.path);
        targets.push_str(&swift_target(i, uses.get(&handler.node_id)));
        exe_deps.push(format!("\"H{i}\""));
        let _ = writeln!(imports, "import H{i}");
        let _ = writeln!(
            registry,
            "        {}: {{ try H{i}.execute($0, $1) }},",
            quoted(&path_str(lang, &handler.path)?)
        );
    }
    exe_deps.push("\"Blok\"".to_owned());
    tree.file(
        "Package.swift",
        swift_manifest(&targets, &exe_deps.join(", "), wanted),
    );
    tree.file("Blok/Blok.swift", SWIFT_BLOK);
    tree.file(
        "Sources/BlokWorker/main.swift",
        SWIFT_MAIN
            .replace("//{{IMPORTS}}", &imports)
            .replace("//{{REGISTRY}}", &registry),
    );
    let job = Job {
        lang,
        build_dir,
        clean: &["Handlers", "Sources"],
        artifact: build_dir.join(super::SWIFT_WORKER),
    };
    let steps = swift_steps(wanted);
    job.ensure(&tree, handlers, &steps).await?;
    Ok(WorkerLaunch::new(
        lang.runtime_id(),
        job.path(super::SWIFT_WORKER)?,
        Vec::<String>::new(),
    ))
}

/// The target of handler `i`: the `Blok` module plus the products its node declares.
fn swift_target(i: usize, packages: Option<&BTreeMap<String, String>>) -> String {
    let target_deps: Vec<String> = std::iter::once("\"Blok\"".to_owned())
        .chain(packages.map(deps::swift::products).unwrap_or_default())
        .collect();
    format!(
        "        .target(name: \"H{i}\", dependencies: [{}], path: \"Handlers/H{i}\"),\n",
        target_deps.join(", ")
    )
}

/// `swift build`; with packages (ADR 0042) only from the `Package.resolved` the build copied
/// from `locks/swift/`, with downloads in the per-user cache.
fn swift_steps(wanted: &[Wanted]) -> Vec<Step> {
    let mut build: Vec<String> = ["build", "-c", "release", "--product", "BlokWorker"]
        .map(str::to_owned)
        .into();
    if !wanted.is_empty() {
        build.push(deps::swift::FROZEN.to_owned());
        build.extend(deps::swift::cache_args());
    }
    vec![Step::new(tool("swift"), build)]
}

/// The packages `handlers` (all of `lang`) declare, merged, and each node's own; the lock itself
/// is checked by `Job::ensure`. The generated manifest names them, so the lock and the build agree.
pub(super) fn declared_packages(
    lang: PolyLang,
    handlers: &[&PolyHandler],
) -> Result<(Vec<Wanted>, PackagesByNode), BlokError> {
    let owned: Vec<PolyHandler> = handlers.iter().map(|h| (*h).clone()).collect();
    let invalid = |why| build::error(lang, "invalid_packages", why);
    let uses = deps::uses_of(&owned).map_err(invalid)?;
    let mut by_lang = deps::wanted(&owned, &uses).map_err(invalid)?;
    Ok((by_lang.remove(&lang).unwrap_or_default(), uses))
}

/// `uses.packages` by node id.
pub(super) type PackagesByNode = BTreeMap<String, BTreeMap<String, String>>;

fn swift_manifest(targets: &str, exe_deps: &str, wanted: &[Wanted]) -> String {
    // Some packages (swift-collections) call libm without linking it on Linux.
    let (packages, link) = if wanted.is_empty() {
        (String::new(), String::new())
    } else {
        (
            format!(
                "    dependencies: [\n{}    ],\n",
                deps::swift::package_lines(wanted)
            ),
            ", linkerSettings: [.linkedLibrary(\"m\", .when(platforms: [.linux]))]".to_owned(),
        )
    };
    format!(
        "// swift-tools-version:5.9\nimport PackageDescription\n\nlet package = Package(\n    name: \"BlokWorker\",\n    platforms: [.macOS(.v13)],\n{packages}    targets: [\n        .target(name: \"Blok\", path: \"Blok\"),\n{targets}        .executableTarget(name: \"BlokWorker\", dependencies: [{exe_deps}], path: \"Sources/BlokWorker\"{link}),\n    ]\n)\n"
    )
}

/// C# handlers get a file-scoped `namespace H<i>;` after their `using` lines; the worker finds the
/// static `Execute(input, ctx)` in that namespace by reflection. Packages (ADR 0042) are restored
/// in locked mode from `locks/csharp/packages.lock.json` before the build.
pub(super) async fn csharp(
    build_dir: &Path,
    handlers: &[&PolyHandler],
) -> Result<WorkerLaunch, BlokError> {
    let lang = PolyLang::CSharp;
    let dotnet = tool("dotnet");
    let (wanted, _) = declared_packages(lang, handlers)?;
    let tfm = csharp_tfm(build_dir, &dotnet, !wanted.is_empty()).await?;
    let mut tree = Tree::default();
    let mut registry = String::new();
    for (i, handler) in handlers.iter().enumerate() {
        let source = read_handler(handler)?;
        let namespace = format!("H{i}");
        let beside = parts::of(build_dir, handler)?;
        let rel = |stem: &str| format!("Handlers/H{i}/Own_{stem}.cs");
        parts::copy_into(&mut tree, &beside, rel, |src| {
            csharp_namespace(src, &namespace)
        });
        if let Some(types) = types::for_build(handler, &parts::joined(&source, &beside)) {
            for (name, text) in types::type_files(lang, types, Some(&namespace)) {
                tree.file(format!("Handlers/H{i}/{name}"), text);
            }
        }
        let source = csharp_namespace(&source, &namespace);
        tree.handler_copy(format!("Handlers/H{i}/Handler.cs"), source, &handler.path);
        let _ = writeln!(
            registry,
            "        [{}] = \"H{i}\",",
            quoted(&path_str(lang, &handler.path)?)
        );
    }
    let (props, items) = deps::csharp::project_items(&wanted);
    tree.file(
        deps::csharp::PROJECT,
        deps::csharp::project(&tfm, &props, &items),
    );
    tree.file(
        "Program.cs",
        CSHARP_MAIN.replace("//{{REGISTRY}}", &registry),
    );
    let job = Job {
        lang,
        build_dir,
        clean: &["Handlers"],
        artifact: build_dir.join("out/BlokWorker.dll"),
    };
    // With packages, `Job::ensure` has restored them from the lock (locked mode) already.
    let build = ["build", "-c", "Release", "-o", "out", "--nologo", "-v", "q"];
    let no_restore = (!wanted.is_empty()).then_some("--no-restore");
    let steps = [Step::new(
        dotnet.clone(),
        build.into_iter().chain(no_restore),
    )];
    job.ensure(&tree, handlers, &steps).await?;
    Ok(WorkerLaunch::new(
        lang.runtime_id(),
        dotnet,
        [job.path("out/BlokWorker.dll")?],
    ))
}

/// The framework of the lock when there are packages (a lock written with one SDK keeps building
/// with a newer one), else the installed SDK's, else the previous build's (a host with no SDK).
async fn csharp_tfm(build_dir: &Path, dotnet: &str, packages: bool) -> Result<String, BlokError> {
    if let Some(tfm) = packages.then(|| locked_tfm(build_dir)).flatten() {
        return Ok(tfm);
    }
    match dotnet_tfm(PolyLang::CSharp, build_dir, dotnet).await {
        Ok(tfm) => Ok(tfm),
        Err(err) => recorded_tfm(build_dir).ok_or(err),
    }
}

/// The framework `locks/csharp/packages.lock.json` of the project of `build_dir` was resolved for.
fn locked_tfm(build_dir: &Path) -> Option<String> {
    let project = build_dir
        .ancestors()
        .find(|dir| dir.file_name().is_some_and(|name| name == ".blok"))?
        .parent()?;
    let lock = deps::locks_dir(project, PolyLang::CSharp).join(deps::csharp::LOCK);
    deps::csharp::lock_tfm(&std::fs::read_to_string(lock).ok()?)
}

/// `net<major>.<minor>` of the installed SDK, so the build never needs another targeting pack.
async fn dotnet_tfm(lang: PolyLang, build_dir: &Path, dotnet: &str) -> Result<String, BlokError> {
    std::fs::create_dir_all(build_dir)
        .map_err(|e| build::error(lang, "node_build_failed", format!("create build dir: {e}")))?;
    let version = build::run(lang, build_dir, &Tree::default(), dotnet, &["--version"]).await?;
    let mut parts = version.trim().split('.');
    match (parts.next(), parts.next()) {
        (Some(major), Some(minor)) if !major.is_empty() => Ok(format!("net{major}.{minor}")),
        _ => Err(build::error(
            lang,
            "missing_host_runtime",
            format!("Unrecognised `dotnet --version` output: {}", version.trim()),
        )),
    }
}

/// `<TargetFramework>` of the previous build. A host with only the .NET runtime (a deploy image)
/// cannot answer `dotnet --version`, which needs an SDK; reusing the recorded framework keeps the
/// fingerprint of a prebuilt worker, so it launches without rebuilding.
fn recorded_tfm(build_dir: &Path) -> Option<String> {
    const OPEN: &str = "<TargetFramework>";
    let project = std::fs::read_to_string(build_dir.join("BlokWorker.csproj")).ok()?;
    let start = project.find(OPEN)? + OPEN.len();
    let len = project.get(start..)?.find("</TargetFramework>")?;
    let tfm = project.get(start..start + len)?.trim();
    (!tfm.is_empty()).then(|| tfm.to_owned())
}

/// Puts the source in `namespace <ns>;`: in the place of its own file-scoped one, else after the
/// leading `using` directives (comments, `#nullable` and blank lines allowed), on the line of the
/// last one, so the compiler counts the lines of the user's file.
fn csharp_namespace(source: &str, ns: &str) -> String {
    let mut lines: Vec<String> = source.lines().map(str::to_owned).collect();
    let mut last_using = None;
    let mut first_code = lines.len();
    for (idx, line) in lines.iter().enumerate() {
        let t = line.trim();
        if t.starts_with("namespace ") {
            if t.ends_with(';') {
                lines[idx] = format!("namespace {ns};");
            }
            return lines.join("\n") + "\n";
        }
        if is_using(t) {
            last_using = Some(idx);
        } else if !(t.is_empty() || t.starts_with("//") || t.starts_with('#')) {
            first_code = idx;
            break;
        }
    }
    match last_using {
        Some(idx) => {
            let _ = write!(lines[idx], " namespace {ns};");
        }
        None if first_code < lines.len() => {
            lines[first_code] = format!("namespace {ns}; {}", lines[first_code]);
        }
        None => lines.push(format!("namespace {ns};")),
    }
    lines.join("\n") + "\n"
}

fn is_using(line: &str) -> bool {
    line.starts_with("using ") && line.ends_with(';') && !line.contains('(')
}

#[cfg(test)]
mod tests {
    use super::{csharp_namespace, recorded_tfm};
    use crate::polyglot::deps::csharp::project;

    #[test]
    fn a_csharp_source_gets_its_namespace_without_moving_a_line() {
        let ns = |source| csharp_namespace(source, "H0");
        assert_eq!(
            ns("#nullable enable\nusing System;\n\nclass A {}\n"),
            "#nullable enable\nusing System; namespace H0;\n\nclass A {}\n"
        );
        assert_eq!(ns("// a\nclass A {}"), "// a\nnamespace H0; class A {}\n");
        assert_eq!(
            ns("using System;\nnamespace Mine;\nclass A {}"),
            "using System;\nnamespace H0;\nclass A {}\n"
        );
        let block = "using System;\nnamespace Mine\n{\n    class A {}\n}\n";
        assert_eq!(ns(block), block);
    }

    #[test]
    fn recorded_tfm_reads_the_framework_of_the_previous_build() {
        let dir = std::env::temp_dir().join(format!("blok-tfm-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(recorded_tfm(&dir), None);
        std::fs::write(dir.join("BlokWorker.csproj"), project("net10.0", "", "")).unwrap();
        assert_eq!(recorded_tfm(&dir).as_deref(), Some("net10.0"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
