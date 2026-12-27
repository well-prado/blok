//! A handler of one language on its own persistent worker, for the tests that run the same case in
//! every language. Interpreted languages run whenever their toolchain is installed; compiled ones
//! only with `BLOK_POLYGLOT_E2E=1`. `BLOK_POLYGLOT_REQUIRE=all` fails what would be skipped.
#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::Arc;

use blok_triggers::{
    LocalWorkerKind, POLYGLOT_REQUIRE_ENV, PolyHandler, PolyLang, WorkerLaunch,
    discover_poly_handler, polyglot_required, prepare_poly_workers,
};

/// A handler ready to be called, and its folder, deleted when this is dropped.
pub struct Ready {
    pub launch: Arc<WorkerLaunch>,
    pub path: PathBuf,
    dir: PathBuf,
}

impl Drop for Ready {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn installed(program: &str, arg: &str) -> bool {
    let key = format!("BLOK_{}_BIN", program.to_ascii_uppercase());
    let bin = std::env::var(key).unwrap_or_else(|_| program.to_owned());
    std::process::Command::new(bin)
        .arg(arg)
        .output()
        .is_ok_and(|out| out.status.success())
}

fn skips(slug: &str, is_compiled: bool, probes: &[(&str, &str)]) -> bool {
    let is_off = is_compiled && std::env::var("BLOK_POLYGLOT_E2E").as_deref() != Ok("1");
    if !is_off && probes.iter().all(|(bin, arg)| installed(bin, arg)) {
        return false;
    }
    assert!(
        !polyglot_required(slug),
        "{slug} is required by {POLYGLOT_REQUIRE_ENV}"
    );
    eprintln!("skip {slug}");
    true
}

fn folder(name: &str, slug: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("blok-{name}-{slug}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("nodes/v1").join(name)).unwrap();
    dir
}

/// What a language needs installed.
const fn probes(lang: PolyLang) -> &'static [(&'static str, &'static str)] {
    match lang {
        PolyLang::Go => &[("go", "version")],
        PolyLang::Rust => &[("cargo", "--version")],
        PolyLang::Ruby => &[("ruby", "--version")],
        PolyLang::Php => &[("php", "--version")],
        PolyLang::Java => &[("java", "-version"), ("javac", "-version")],
        PolyLang::Kotlin => &[
            ("kotlinc", "-version"),
            ("java", "-version"),
            ("javac", "-version"),
        ],
        PolyLang::CSharp => &[("dotnet", "--version")],
        PolyLang::Elixir => &[("elixir", "--version")],
        PolyLang::Swift => &[("swift", "--version")],
        PolyLang::Dart => &[("dart", "--version")],
    }
}

/// Whether the tests of `lang` run here.
pub fn has_poly(lang: PolyLang) -> bool {
    let is_compiled = !matches!(lang, PolyLang::Ruby | PolyLang::Php | PolyLang::Elixir);
    !skips(lang.slug(), is_compiled, probes(lang))
}

/// `source` as the handler `file` of `node_id`, its worker built; `None` where the language is not
/// installed.
pub async fn poly(lang: PolyLang, node_id: &str, file: &str, source: &str) -> Option<Ready> {
    if !has_poly(lang) {
        return None;
    }
    let name = file.split('.').next().unwrap();
    let dir = folder(name, lang.slug());
    let node = dir.join("nodes/v1").join(name);
    let contract = node.join(format!("{name}.contract.json"));
    std::fs::write(&contract, "{}").unwrap();
    std::fs::write(node.join(file), source).unwrap();
    let (_, path) = discover_poly_handler(&contract).unwrap();
    let handlers = [PolyHandler {
        lang,
        node_id: node_id.to_owned(),
        path: path.clone(),
        types: None,
    }];
    let workers = prepare_poly_workers(&dir, &handlers).await;
    let Some(Ok(launch)) = workers.get(&lang) else {
        let why = workers.get(&lang);
        panic!("{} worker failed to prepare: {why:?}", lang.slug());
    };
    Some(Ready {
        launch: Arc::clone(launch),
        path,
        dir,
    })
}

const fn program(kind: LocalWorkerKind) -> (&'static str, &'static str) {
    match kind {
        LocalWorkerKind::NodeJs => ("nodejs", "node"),
        LocalWorkerKind::Bun => ("bun", "bun"),
        LocalWorkerKind::Python3 => ("python3", "python3"),
    }
}

/// Whether the tests of `kind` run here.
pub fn has_script(kind: LocalWorkerKind) -> bool {
    let (slug, program) = program(kind);
    !skips(slug, false, &[(program, "--version")])
}

/// The same for JavaScript (`node`, `bun`) and Python, whose worker needs no build.
pub fn script(kind: LocalWorkerKind, file: &str, source: &str) -> Option<Ready> {
    if !has_script(kind) {
        return None;
    }
    let (slug, _) = program(kind);
    let name = file.split('.').next().unwrap();
    let dir = folder(name, slug);
    let path = dir.join("nodes/v1").join(name).join(file);
    std::fs::write(&path, source).unwrap();
    Some(Ready {
        launch: Arc::new(kind.launch()),
        path,
        dir,
    })
}
