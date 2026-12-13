//! libkrun for `blokctl dev --vm`, so a machine needs nothing but `blokctl`: one bundle per target
//! (libkrun built without its GPU support, libkrunfw and `blok-vm`) from BLOK's releases, downloaded
//! on first use and checked against a SHA-256 kept here (ADR 0026).

use std::path::{Path, PathBuf};

use blok_domain::BlokError;
use sha2::{Digest, Sha256};

use crate::commands::dev_vm::vm_error;
use crate::commands::dev_vm_image::untar;
use crate::project::cli_io;

/// The release the bundles come from (`.github/workflows/blok-vm-release.yml`), also their folder
/// in `~/.blok/vm`: a new bundle is a new release, so two `blokctl` versions never share one.
const RELEASE: &str = "blok-vm-v1";
/// Each target's bundle and its SHA-256, from the `.sha256` files of `RELEASE`. A bundle's hash is
/// known only once it is built, so the release comes before the `blokctl` that lists it. libkrun
/// runs on Apple Silicon Macs and on Linux.
const BUNDLES: &[(&str, &str)] = &[
    (
        "aarch64-apple-darwin",
        "a892e371c8c8407a093a017807d1e7a00e4e97cef3edfa299ef0b6c63af9b5fc",
    ),
    (
        "x86_64-unknown-linux-gnu",
        "4f158893c0f287ab543dfb8974ecfabe2c9844d3fbcc9c245ce9c406d844f07e",
    ),
    (
        "aarch64-unknown-linux-gnu",
        "1927c0db93a66bcdbb8d3818a8c95576da3b19dde8e9a6df5867e109004a5aca",
    ),
];

/// Where the bundle unpacks: the first place `blokctl` looks for libkrun and `blok-vm`.
pub(crate) fn dir(home: &Path) -> PathBuf {
    home.join(RELEASE)
}

/// Downloads this machine's bundle into `dir(home)`.
pub(crate) async fn install(home: &Path) -> Result<(), BlokError> {
    let target = host_target();
    let Some((_, sha256)) = BUNDLES.iter().find(|(t, _)| *t == target) else {
        return Err(vm_error(format!(
            "BLOK publishes no libkrun for {target}: install libkrun (macOS: `brew tap slp/krun \
             && brew trust --tap slp/krun && brew install slp/krun/libkrun`; Linux: your \
             distribution's libkrun package) and build \
             blok-vm (`cargo build -p blok-vm`, beside blokctl or at BLOK_VM_HELPER), or run \
             `blokctl dev` without --vm"
        )));
    };
    let url = format!(
        "https://github.com/well-prado/blok/releases/download/{RELEASE}/blok-vm-{target}.tar.gz"
    );
    fetch(&url, sha256, &dir(home)).await
}

/// Downloads `url` and unpacks it into `dir`, only if its SHA-256 is `sha256`.
async fn fetch(url: &str, sha256: &str, dir: &Path) -> Result<(), BlokError> {
    let failed = |e: reqwest::Error| vm_error(format!("download {url}: {e}"));
    let response = reqwest::get(url)
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(failed)?;
    let size = response.content_length().map_or_else(
        || "size unknown".to_owned(),
        |n| format!("{}.{} MB", n / 1_000_000, n % 1_000_000 / 100_000),
    );
    eprintln!("blok: downloading libkrun for the dev VM ({size}) from {url}, once");
    let bytes = response.bytes().await.map_err(failed)?;
    let got = format!("{:x}", Sha256::digest(&bytes));
    if got != sha256 {
        return Err(vm_error(format!(
            "{url} has SHA-256 {got}, not {sha256}: nothing was installed"
        )));
    }
    // Unpacked beside `dir` and renamed: a bundle cut short never looks installed.
    let partial = dir.with_extension("partial");
    for stale in [&partial, dir] {
        if stale.exists() {
            std::fs::remove_dir_all(stale).map_err(|e| cli_io("clear the libkrun folder", &e))?;
        }
    }
    std::fs::create_dir_all(&partial).map_err(|e| cli_io("create the libkrun folder", &e))?;
    untar(&bytes, &partial.join("bundle.tar.gz"), &partial)?;
    std::fs::rename(&partial, dir).map_err(|e| cli_io("finish the libkrun folder", &e))
}

/// This `blokctl`'s release target, as the bundles are named.
fn host_target() -> String {
    let os = match std::env::consts::OS {
        "macos" => "apple-darwin",
        "linux" => "unknown-linux-gnu",
        other => other,
    };
    format!("{}-{os}", std::env::consts::ARCH)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use sha2::{Digest, Sha256};

    use super::{dir, fetch};
    use crate::commands::dev_vm::{LIBKRUN, locate};

    /// A gzipped tar of `files`, as the release workflow packs a bundle.
    fn bundle(scratch: &Path, files: &[&str]) -> Vec<u8> {
        let content = scratch.join("content");
        std::fs::create_dir_all(&content).unwrap();
        for name in files {
            std::fs::write(content.join(name), name).unwrap();
        }
        let tarball = scratch.join("bundle.tar.gz");
        let packed = std::process::Command::new("tar")
            .arg("-czf")
            .arg(&tarball)
            .arg("-C")
            .arg(&content)
            .arg(".")
            .status()
            .unwrap();
        assert!(packed.success());
        std::fs::read(tarball).unwrap()
    }

    async fn serve(bytes: Vec<u8>) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = axum::Router::new().route(
            "/bundle.tar.gz",
            axum::routing::get(move || {
                let bytes = bytes.clone();
                async move { bytes }
            }),
        );
        tokio::spawn(async move { axum::serve(listener, app).await });
        format!("http://{addr}/bundle.tar.gz")
    }

    #[tokio::test]
    async fn the_bundle_lands_only_with_its_sha256_and_is_found_first() {
        let scratch = std::env::temp_dir().join(format!("blok-vm-bundle-{}", std::process::id()));
        let bytes = bundle(&scratch, &[LIBKRUN, "blok-vm"]);
        let sha256 = format!("{:x}", Sha256::digest(&bytes));
        let url = serve(bytes).await;
        let home = scratch.join("home");

        let wrong = fetch(&url, &"0".repeat(64), &dir(&home)).await.unwrap_err();
        assert!(wrong.message.contains("nothing was installed"), "{wrong}");
        assert!(!dir(&home).exists());
        let missing = url.replace("bundle.tar.gz", "other.tar.gz");
        assert!(fetch(&missing, &sha256, &dir(&home)).await.is_err());

        fetch(&url, &sha256, &dir(&home)).await.unwrap();
        let found = locate(&home).unwrap();
        assert_eq!(
            found,
            Some((dir(&home).join("blok-vm"), dir(&home).join(LIBKRUN)))
        );
        // A second download replaces the first.
        fetch(&url, &sha256, &dir(&home)).await.unwrap();
        assert!(!dir(&home).with_extension("partial").exists());
        std::fs::remove_dir_all(scratch).unwrap();
    }
}
