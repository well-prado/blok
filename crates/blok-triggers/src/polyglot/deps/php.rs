//! PHP packages through Composer: a generated `composer.json`, `locks/php/composer.lock`, and
//! `composer install --no-dev` from the lock into `vendor/` of the build dir, whose
//! `vendor/autoload.php` the worker requires before loading handlers.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::{DepsBackend, Wanted, run_tool};
use crate::polyglot::PolyLang;

/// The autoloader the PHP worker requires, relative to the build dir.
pub const AUTOLOAD: &str = "vendor/autoload.php";

#[derive(Debug)]
pub struct Php;

pub static PHP: Php = Php;

/// The `ext-*` requirements of a `composer.lock` that `loaded` (lowercase `php -m` names) lacks,
/// each with the package that needs it.
pub fn missing_extensions(lock: &str, loaded: &BTreeSet<String>) -> BTreeMap<String, String> {
    let Ok(lock) = serde_json::from_str::<serde_json::Value>(lock) else {
        return BTreeMap::new();
    };
    let packages = lock
        .get("packages")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|pkg| Some((pkg.get("name")?.as_str()?, pkg.get("require")?.as_object()?)));
    let platform = lock
        .get("platform")
        .and_then(serde_json::Value::as_object)
        .map(|req| ("the project", req));
    let mut missing = BTreeMap::new();
    for (who, require) in packages.chain(platform) {
        for name in require.keys() {
            let Some(ext) = name.strip_prefix("ext-") else {
                continue;
            };
            if !loaded.contains(&ext.to_lowercase()) {
                missing
                    .entry(ext.to_owned())
                    .or_insert_with(|| who.to_owned());
            }
        }
    }
    missing
}

fn check_extensions(build_dir: &Path) -> Result<(), String> {
    let lock = std::fs::read_to_string(build_dir.join("composer.lock"))
        .map_err(|e| format!("read composer.lock: {e}"))?;
    let modules = run_tool(PolyLang::Php, build_dir, "php", &["-m"])?;
    let loaded = modules
        .lines()
        .map(|l| l.trim().to_lowercase())
        .filter(|l| !l.is_empty() && !l.starts_with('['))
        .collect();
    let missing = missing_extensions(&lock, &loaded);
    if missing.is_empty() {
        return Ok(());
    }
    let list: Vec<String> = missing
        .iter()
        .map(|(ext, who)| format!("ext-{ext} (needed by {who})"))
        .collect();
    Err(format!(
        "The PHP here lacks the extension(s) {}: install them (Debian: php-<name>) or choose packages that do not need them.",
        list.join(", ")
    ))
}

impl DepsBackend for Php {
    fn lang(&self) -> PolyLang {
        PolyLang::Php
    }

    fn accepts_name(&self, name: &str) -> bool {
        let part = |p: &str| {
            p.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
                && p.chars().all(|c| {
                    c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.')
                })
        };
        matches!(name.split_once('/'), Some((vendor, package)) if part(vendor) && part(package))
    }

    fn check_version(&self, _name: &str, version: &str) -> Result<(), String> {
        if version.trim().is_empty() || version.contains(['\n', '"']) {
            return Err(format!(
                "\"{version}\" is not a Composer version constraint"
            ));
        }
        Ok(())
    }

    fn lock_files(&self) -> &'static [&'static str] {
        &["composer.lock"]
    }

    fn write_manifest(&self, build_dir: &Path, wanted: &[Wanted]) -> Result<(), String> {
        let require: serde_json::Map<String, serde_json::Value> = wanted
            .iter()
            .map(|w| (w.name.clone(), serde_json::Value::String(w.version.clone())))
            .collect();
        let manifest = serde_json::json!({ "require": require });
        let text = serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())?;
        std::fs::write(build_dir.join("composer.json"), format!("{text}\n"))
            .map_err(|e| format!("write composer.json: {e}"))
    }

    fn resolve(&self, build_dir: &Path) -> Result<Vec<PathBuf>, String> {
        run_tool(
            PolyLang::Php,
            build_dir,
            "composer",
            &[
                "update",
                "--no-install",
                "--no-scripts",
                "--no-plugins",
                "--no-interaction",
            ],
        )?;
        Ok(vec![build_dir.join("composer.lock")])
    }

    fn install_frozen(&self, build_dir: &Path) -> Result<(), String> {
        check_extensions(build_dir)?;
        run_tool(
            PolyLang::Php,
            build_dir,
            "composer",
            &[
                "install",
                "--no-interaction",
                "--no-dev",
                "--no-scripts",
                "--no-plugins",
                "--no-progress",
                "--optimize-autoloader",
            ],
        )?;
        if build_dir.join(AUTOLOAD).is_file() {
            Ok(())
        } else {
            Err(format!("composer install did not write {AUTOLOAD}"))
        }
    }

    /// Downloads the locked packages into the stage's cache from `locks/php/` alone (a
    /// `composer.json` made from its `packages.json`), so the stage's `blokctl build` installs
    /// them offline.
    fn docker_install(&self) -> &'static str {
        "mkdir -p /tmp/blok-php && cd /tmp/blok-php \
         && cp /app/locks/php/composer.lock . \
         && php -r 'echo json_encode([\"require\" => json_decode(file_get_contents(\"/app/locks/php/packages.json\"))]);' > composer.json \
         && COMPOSER_CACHE_DIR=\"$BLOK_DEPS_CACHE/php\" composer install --no-dev --no-scripts --no-plugins --no-autoloader --no-interaction --no-progress \
         && cd /app && rm -rf /tmp/blok-php"
    }

    fn cache_env(&self, cache_root: &Path) -> Vec<(String, String)> {
        vec![(
            "COMPOSER_CACHE_DIR".into(),
            cache_root.display().to_string(),
        )]
    }
}
