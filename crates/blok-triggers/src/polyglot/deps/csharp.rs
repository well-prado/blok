//! C# packages: `PackageReference` items in the generated `BlokWorker.csproj`, locked by `NuGet` in
//! `packages.lock.json` (`RestorePackagesWithLockFile`), installed with `dotnet restore --locked-mode`.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use super::{DepsBackend, Wanted, run_tool};
use crate::polyglot::PolyLang;

#[derive(Debug)]
pub struct CSharp;

pub static CSHARP: CSharp = CSharp;

/// The generated project, also the manifest `deps lock` resolves.
pub const PROJECT: &str = "BlokWorker.csproj";
pub const LOCK: &str = "packages.lock.json";
/// Frozen restore: fails when the lock does not match the project's `PackageReference`s.
pub const RESTORE_LOCKED: &[&str] = &["restore", "--locked-mode", "--nologo", "-v", "q"];

/// The `PackageReference` lines of `wanted` (one per package) and the properties that turn the
/// lock on; empty without packages, so a project with none builds exactly as before.
pub fn project_items(wanted: &[Wanted]) -> (String, String) {
    if wanted.is_empty() {
        return (String::new(), String::new());
    }
    let props = "    <RestorePackagesWithLockFile>true</RestorePackagesWithLockFile>\n    \
                 <RollForward>LatestMajor</RollForward>\n"
        .to_owned();
    let mut items = String::from("  <ItemGroup>\n");
    let mut last = "";
    for w in wanted {
        if w.name != last {
            let _ = writeln!(
                items,
                "    <PackageReference Include=\"{}\" Version=\"{}\" />",
                xml(&w.name),
                xml(&w.version)
            );
            last = &w.name;
        }
    }
    items.push_str("  </ItemGroup>\n");
    (props, items)
}

fn xml(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
}

/// The target framework a lock was resolved for (`net9.0`): the worker keeps building for it, so a
/// lock written with one SDK installs the same packages with a newer one (the build stage's).
pub fn lock_tfm(lock: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(lock).ok()?;
    value
        .get("dependencies")?
        .as_object()?
        .keys()
        .find(|tfm| !tfm.contains('/'))
        .cloned()
}

/// `net<major>.<minor>` of the installed SDK.
fn sdk_tfm(dir: &Path) -> Result<String, String> {
    let version = run_tool(PolyLang::CSharp, dir, "dotnet", &["--version"])?;
    let mut parts = version.trim().split('.');
    match (parts.next(), parts.next()) {
        (Some(major), Some(minor)) if !major.is_empty() => Ok(format!("net{major}.{minor}")),
        _ => Err(format!(
            "unrecognised `dotnet --version` output: {}",
            version.trim()
        )),
    }
}

impl DepsBackend for CSharp {
    fn lang(&self) -> PolyLang {
        PolyLang::CSharp
    }

    /// A `NuGet` id: letters, digits, `.`, `_`, `-`.
    fn accepts_name(&self, name: &str) -> bool {
        name.chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    }

    /// A `NuGet` version or range: `2.14.1` (that or newer), `[2.14.1]`, `[2.0,3.0)`.
    fn check_version(&self, _name: &str, version: &str) -> Result<(), String> {
        let ok = !version.is_empty()
            && version.chars().any(|c| c.is_ascii_digit())
            && version.chars().all(|c| {
                c.is_ascii_alphanumeric()
                    || matches!(c, '.' | '-' | '+' | '[' | ']' | '(' | ')' | ',' | '*' | ' ')
            });
        if ok {
            Ok(())
        } else {
            Err("not a NuGet version or range (2.14.1, [2.14.1], [2.0,3.0))".to_owned())
        }
    }

    fn lock_files(&self) -> &'static [&'static str] {
        &[LOCK]
    }

    /// A worker build has written the whole project already (with the lock's framework); `deps
    /// lock` gets one for the installed SDK.
    fn write_manifest(&self, build_dir: &Path, wanted: &[Wanted]) -> Result<(), String> {
        let path = build_dir.join(PROJECT);
        if path.is_file() {
            return Ok(());
        }
        let tfm = sdk_tfm(build_dir)?;
        let (props, items) = project_items(wanted);
        std::fs::write(&path, project(&tfm, &props, &items))
            .map_err(|e| format!("write {PROJECT}: {e}"))
    }

    fn resolve(&self, build_dir: &Path) -> Result<Vec<PathBuf>, String> {
        let _ = std::fs::remove_file(build_dir.join(LOCK));
        let args = ["restore", "--force-evaluate", "--nologo", "-v", "q"];
        run_tool(PolyLang::CSharp, build_dir, "dotnet", &args)?;
        Ok(vec![build_dir.join(LOCK)])
    }

    fn install_frozen(&self, build_dir: &Path) -> Result<(), String> {
        run_tool(PolyLang::CSharp, build_dir, "dotnet", RESTORE_LOCKED).map(drop)
    }

    /// The lock alone cannot be restored (`NuGet` needs the project): the stage's `blokctl build`
    /// restores it in locked mode into the same cache.
    fn docker_install(&self) -> &'static str {
        "true"
    }

    /// The `NuGet` cache plus quiet first-run defaults.
    fn cache_env(&self, cache_root: &Path) -> Vec<(String, String)> {
        vec![
            (
                "NUGET_PACKAGES".to_owned(),
                cache_root.join("packages").display().to_string(),
            ),
            ("DOTNET_CLI_TELEMETRY_OPTOUT".to_owned(), "1".to_owned()),
            ("DOTNET_NOLOGO".to_owned(), "1".to_owned()),
        ]
    }
}

/// The worker project. `props` and `items` come from [`project_items`].
pub fn project(tfm: &str, props: &str, items: &str) -> String {
    format!(
        "<Project Sdk=\"Microsoft.NET.Sdk\">\n  <PropertyGroup>\n    <OutputType>Exe</OutputType>\n    <TargetFramework>{tfm}</TargetFramework>\n    <ImplicitUsings>enable</ImplicitUsings>\n    <Nullable>enable</Nullable>\n    <AssemblyName>BlokWorker</AssemblyName>\n    <InvariantGlobalization>true</InvariantGlobalization>\n    <EnableDefaultCompileItems>false</EnableDefaultCompileItems>\n{props}  </PropertyGroup>\n  <ItemGroup>\n    <Compile Include=\"Program.cs\" />\n    <Compile Include=\"Handlers/**/*.cs\" />\n  </ItemGroup>\n{items}</Project>\n"
    )
}

#[cfg(test)]
mod tests {
    use super::{CSHARP, DepsBackend, Wanted, lock_tfm, project_items};

    #[test]
    fn package_references_are_merged_by_name() {
        let w = |node: &str| Wanted {
            name: "Humanizer.Core".into(),
            version: "2.14.1".into(),
            node_id: node.into(),
        };
        let (props, items) = project_items(&[w("a"), w("b")]);
        assert!(props.contains("RestorePackagesWithLockFile"));
        assert_eq!(items.matches("PackageReference").count(), 1, "{items}");
        assert_eq!(project_items(&[]), (String::new(), String::new()));
    }

    #[test]
    fn names_versions_and_the_lock_framework() {
        assert!(CSHARP.accepts_name("Humanizer.Core"));
        assert!(!CSHARP.accepts_name("github.com/x/y"));
        assert!(CSHARP.check_version("x", "[2.0,3.0)").is_ok());
        assert!(CSHARP.check_version("x", "latest").is_err());
        let lock = r#"{"version":1,"dependencies":{"net9.0":{}}}"#;
        assert_eq!(lock_tfm(lock).as_deref(), Some("net9.0"));
    }
}
