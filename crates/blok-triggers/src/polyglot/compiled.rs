//! Natively compiled polyglot workers (Go, Rust, Swift, C#): a generated program links every
//! handler of the language and dispatches by handler path.

use std::fmt::Write as _;
use std::path::Path;

use blok_domain::BlokError;

use super::build::{self, Job, Step, Tree, path_str, quoted, read_handler};
use super::{PolyHandler, PolyLang, set_package, tool, types};
use crate::local_worker::WorkerLaunch;

const GO_MAIN: &str = include_str!("shims/go_main.go");
/// The `blokworker/blok` package handlers import: `blok.Sql`, `blok.SqlBatch`, `blok.CtxOf`, `blok.NewError`.
const GO_BLOK: &str = include_str!("shims/go_blok.go");
const RUST_MAIN: &str = include_str!("shims/rust_main.rs");
const SWIFT_MAIN: &str = include_str!("shims/swift_main.swift");
/// The `Blok` module handlers import: `sql`, `sqlBatch`, `Ctx`, `BlokError`.
const SWIFT_BLOK: &str = include_str!("shims/swift_blok.swift");
const CSHARP_MAIN: &str = include_str!("shims/Program.cs");

const GO_MOD: &str = "module blokworker\n\ngo 1.21\n";
// The comment line is part of the build's fingerprint: it also retires caches marked fresh by a
// build whose binary went to CARGO_TARGET_DIR.
const RUST_MANIFEST: &str = r#"# Built with `cargo build --target-dir target`, whatever CARGO_TARGET_DIR says.
[package]
name = "blok-worker"
version = "0.0.0"
edition = "2021"
publish = false

[[bin]]
name = "worker"
path = "src/main.rs"

[dependencies]
serde = { version = "1", features = ["derive"] }
serde_json = { version = "1", features = ["raw_value"] }

[workspace]
"#;

pub(super) async fn go(
    build_dir: &Path,
    handlers: &[&PolyHandler],
) -> Result<WorkerLaunch, BlokError> {
    let lang = PolyLang::Go;
    let mut tree = Tree::default();
    let mut imports = String::new();
    let mut registry = String::new();
    for (i, handler) in handlers.iter().enumerate() {
        let source = read_handler(handler)?;
        let package = format!("h{i}");
        if let Some(types) = types::for_build(handler, &source) {
            for (name, text) in types::type_files(lang, types, Some(&package)) {
                tree.file(format!("handlers/{package}/{name}"), text);
            }
        }
        tree.file(
            format!("handlers/{package}/blok_entry.go"),
            types::go_entry(&package),
        );
        let source = set_package(&source, &format!("package {package}"));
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
    tree.file("go.mod", GO_MOD);
    tree.file("blok/blok.go", GO_BLOK);
    tree.file(
        "main.go",
        GO_MAIN
            .replace("//{{IMPORTS}}", &imports)
            .replace("//{{REGISTRY}}", &registry),
    );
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
    tree.file("Cargo.toml", RUST_MANIFEST);
    tree.file(
        "src/main.rs",
        RUST_MAIN
            .replace("//{{MODULES}}", &modules)
            .replace("//{{REGISTRY}}", &registry),
    );
    let job = Job {
        lang,
        build_dir,
        clean: &["src"],
        artifact: build_dir.join("target/release/worker"),
    };
    // An explicit target dir: a CARGO_TARGET_DIR in the environment would put the fresh binary
    // elsewhere, and the launch would run a stale one (see RUST_MANIFEST).
    let args = ["build", "--release", "--quiet", "--target-dir", "target"];
    let steps = [Step::new(tool("cargo"), args)];
    job.ensure(&tree, handlers, &steps).await?;
    Ok(WorkerLaunch::new(
        lang.runtime_id(),
        job.path("target/release/worker")?,
        Vec::<String>::new(),
    ))
}

/// One `SwiftPM` target per handler (each file defines its own `execute`), each depending on the
/// `Blok` module (`import Blok`), plus the executable.
pub(super) async fn swift(
    build_dir: &Path,
    handlers: &[&PolyHandler],
) -> Result<WorkerLaunch, BlokError> {
    let lang = PolyLang::Swift;
    let mut tree = Tree::default();
    let mut targets = String::new();
    let mut deps = Vec::new();
    let mut imports = String::new();
    let mut registry = String::new();
    for (i, handler) in handlers.iter().enumerate() {
        let source = read_handler(handler)?;
        if let Some(types) = types::for_build(handler, &source) {
            for (name, text) in types::type_files(lang, types, None) {
                tree.file(format!("Handlers/H{i}/{name}"), text);
            }
        }
        let source = if source.contains("public func execute(") {
            source
        } else {
            source.replacen("func execute(", "public func execute(", 1)
        };
        tree.handler_copy(
            format!("Handlers/H{i}/Handler.swift"),
            source,
            &handler.path,
        );
        let _ = writeln!(
            targets,
            "        .target(name: \"H{i}\", dependencies: [\"Blok\"], path: \"Handlers/H{i}\"),"
        );
        deps.push(format!("\"H{i}\""));
        let _ = writeln!(imports, "import H{i}");
        let _ = writeln!(
            registry,
            "        {}: {{ try H{i}.execute($0, $1) }},",
            quoted(&path_str(lang, &handler.path)?)
        );
    }
    deps.push("\"Blok\"".to_owned());
    tree.file("Package.swift", swift_manifest(&targets, &deps.join(", ")));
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
        artifact: build_dir.join(".build/release/BlokWorker"),
    };
    let steps = [Step::new(
        tool("swift"),
        ["build", "-c", "release", "--product", "BlokWorker"],
    )];
    job.ensure(&tree, handlers, &steps).await?;
    Ok(WorkerLaunch::new(
        lang.runtime_id(),
        job.path(".build/release/BlokWorker")?,
        Vec::<String>::new(),
    ))
}

fn swift_manifest(targets: &str, deps: &str) -> String {
    format!(
        "// swift-tools-version:5.9\nimport PackageDescription\n\nlet package = Package(\n    name: \"BlokWorker\",\n    platforms: [.macOS(.v13)],\n    targets: [\n        .target(name: \"Blok\", path: \"Blok\"),\n{targets}        .executableTarget(name: \"BlokWorker\", dependencies: [{deps}], path: \"Sources/BlokWorker\"),\n    ]\n)\n"
    )
}

/// C# handlers get a file-scoped `namespace H<i>;` after their `using` lines; the worker finds the
/// static `Execute(input, ctx)` in that namespace by reflection.
pub(super) async fn csharp(
    build_dir: &Path,
    handlers: &[&PolyHandler],
) -> Result<WorkerLaunch, BlokError> {
    let lang = PolyLang::CSharp;
    let dotnet = tool("dotnet");
    let tfm = match dotnet_tfm(lang, build_dir, &dotnet).await {
        Ok(tfm) => tfm,
        Err(err) => recorded_tfm(build_dir).ok_or(err)?,
    };
    let mut tree = Tree::default();
    let mut registry = String::new();
    for (i, handler) in handlers.iter().enumerate() {
        let source = read_handler(handler)?;
        if let Some(types) = types::for_build(handler, &source) {
            for (name, text) in types::type_files(lang, types, Some(&format!("H{i}"))) {
                tree.file(format!("Handlers/H{i}/{name}"), text);
            }
        }
        let source = csharp_namespace(&source, &format!("H{i}"));
        tree.handler_copy(format!("Handlers/H{i}/Handler.cs"), source, &handler.path);
        let _ = writeln!(
            registry,
            "        [{}] = \"H{i}\",",
            quoted(&path_str(lang, &handler.path)?)
        );
    }
    tree.file("BlokWorker.csproj", csharp_project(&tfm));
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
    let steps = [Step::new(
        dotnet.clone(),
        ["build", "-c", "Release", "-o", "out", "--nologo", "-v", "q"],
    )];
    job.ensure(&tree, handlers, &steps).await?;
    Ok(WorkerLaunch::new(
        lang.runtime_id(),
        dotnet,
        [job.path("out/BlokWorker.dll")?],
    ))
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

fn csharp_project(tfm: &str) -> String {
    format!(
        "<Project Sdk=\"Microsoft.NET.Sdk\">\n  <PropertyGroup>\n    <OutputType>Exe</OutputType>\n    <TargetFramework>{tfm}</TargetFramework>\n    <ImplicitUsings>enable</ImplicitUsings>\n    <Nullable>enable</Nullable>\n    <AssemblyName>BlokWorker</AssemblyName>\n    <InvariantGlobalization>true</InvariantGlobalization>\n    <EnableDefaultCompileItems>false</EnableDefaultCompileItems>\n  </PropertyGroup>\n  <ItemGroup>\n    <Compile Include=\"Program.cs\" />\n    <Compile Include=\"Handlers/**/*.cs\" />\n  </ItemGroup>\n</Project>\n"
    )
}

/// Inserts `namespace <ns>;` after the leading `using` directives (comments and blank lines allowed).
fn csharp_namespace(source: &str, ns: &str) -> String {
    let lines: Vec<&str> = source.lines().collect();
    let mut insert_at = 0;
    for (idx, line) in lines.iter().enumerate() {
        let t = line.trim();
        if t.starts_with("using ") && t.ends_with(';') && !t.contains('(') {
            insert_at = idx + 1;
        } else if !(t.is_empty() || t.starts_with("//")) {
            break;
        }
    }
    let mut out = lines[..insert_at].join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    let _ = writeln!(out, "namespace {ns};");
    out.push_str(&lines[insert_at..].join("\n"));
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::{csharp_project, recorded_tfm};

    #[test]
    fn recorded_tfm_reads_the_framework_of_the_previous_build() {
        let dir = std::env::temp_dir().join(format!("blok-tfm-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(recorded_tfm(&dir), None);
        std::fs::write(dir.join("BlokWorker.csproj"), csharp_project("net10.0")).unwrap();
        assert_eq!(recorded_tfm(&dir).as_deref(), Some("net10.0"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
