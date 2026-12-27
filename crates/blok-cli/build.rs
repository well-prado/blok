//! Packs Studio's built screens (`apps/studio/dist`) into the binary, so an installed `blokctl`
//! opens Studio with nothing beside it (BLOK-433). A build without them works and says so on the
//! page; `BLOK_STUDIO_DIST`, which the release sets, makes them required.

use std::fmt::Write as _;
use std::io::{Error, Result, Write as _};
use std::path::{Path, PathBuf};

use flate2::Compression;
use flate2::write::GzEncoder;

fn main() -> Result<()> {
    println!("cargo:rerun-if-env-changed=BLOK_STUDIO_DIST");
    let asked = std::env::var_os("BLOK_STUDIO_DIST").map(PathBuf::from);
    let required = asked.is_some();
    let dist = asked.unwrap_or_else(|| PathBuf::from("../../apps/studio/dist"));
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap_or_default());
    let mut files = Vec::new();
    if dist.join("index.html").is_file() {
        println!("cargo:rerun-if-changed={}", dist.display());
        collect(&dist, &dist, &mut files)?;
    } else if required {
        let why = format!(
            "BLOK_STUDIO_DIST: there is no {}/index.html",
            dist.display()
        );
        return Err(Error::other(why));
    } else {
        // Without a path of its own Cargo would run this again at any change of the crate.
        println!("cargo:rerun-if-changed=build.rs");
    }
    files.sort();
    let mut table = String::from("&[\n");
    for (at, name) in files.iter().enumerate() {
        let packed = format!("studio-{at}.gz");
        let mut gzip = GzEncoder::new(
            std::fs::File::create(out.join(&packed))?,
            Compression::best(),
        );
        gzip.write_all(&std::fs::read(dist.join(name))?)?;
        gzip.finish()?;
        let bytes = format!("include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{packed}\"))");
        writeln!(table, "    ({name:?}, {bytes}),").map_err(Error::other)?;
    }
    table.push_str("]\n");
    std::fs::write(out.join("studio_screens.rs"), table)
}

/// Every file under `dir`, named from `root` with `/`.
fn collect(root: &Path, dir: &Path, files: &mut Vec<String>) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            collect(root, &path, files)?;
        } else if path.extension().is_none_or(|e| e != "map") {
            let name = path.strip_prefix(root).map_err(Error::other)?;
            files.push(name.to_string_lossy().replace('\\', "/"));
        }
    }
    Ok(())
}
