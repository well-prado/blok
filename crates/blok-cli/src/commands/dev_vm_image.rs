//! The root filesystem of `blokctl dev --vm`: the production image's base, pulled from its
//! registry, with the production image's run-time steps run inside the VM (ADR 0026).

use std::path::{Path, PathBuf};

use blok_domain::BlokError;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::commands::deploy::BASE_IMAGE;
use crate::commands::dev_vm::{Vm, vm_error};
use crate::project::cli_io;

const REGISTRY: &str = "https://registry-1.docker.io";
const INDEX_TYPES: &str = "application/vnd.oci.image.index.v1+json, \
     application/vnd.docker.distribution.manifest.list.v2+json, \
     application/vnd.oci.image.manifest.v1+json, \
     application/vnd.docker.distribution.manifest.v2+json";
/// Marks a finished image; it holds the base's manifest digest.
const DONE: &str = ".blok-image";

/// The image for `steps`, built once and kept in `home/images/`.
pub(crate) async fn ensure(vm: &Vm, home: &Path, steps: &[String]) -> Result<PathBuf, BlokError> {
    let script = build_script(steps);
    let mut hash = Sha256::new();
    hash.update(format!("{BASE_IMAGE}\n{}\n{script}", guest_arch()));
    let key = format!("{:x}", hash.finalize())[..16].to_owned();
    let images = images_dir(home)?;
    let root = images.join(&key);
    if root.join(DONE).is_file() {
        return Ok(root);
    }
    eprintln!("blok: building the dev VM image ({BASE_IMAGE} and the project's runtimes), once");
    let partial = images.join(format!("{key}.partial"));
    if partial.exists() {
        std::fs::remove_dir_all(&partial).map_err(|e| cli_io("clear a failed image", &e))?;
    }
    std::fs::create_dir_all(&partial).map_err(|e| cli_io("create the image", &e))?;
    let digest = pull(&partial, &images).await?;
    let work = home.join("work");
    std::fs::create_dir_all(&work).map_err(|e| cli_io("create the VM work folder", &e))?;
    vm.run(&partial, &work, &script, &images.join(format!("{key}.log")))
        .await?;
    std::fs::write(partial.join(DONE), digest).map_err(|e| cli_io("mark the image", &e))?;
    std::fs::rename(&partial, &root).map_err(|e| cli_io("finish the image", &e))?;
    Ok(root)
}

/// The steps, after what the VM needs and a container gets for free: the host unpacked the image
/// as its own user, so the files go back to root, and the temp folders get their sticky mode.
fn build_script(steps: &[String]) -> String {
    let mut script = String::from(
        "set -e\n\
         export DEBIAN_FRONTEND=noninteractive\n\
         find / -xdev -exec chown -h 0:0 {} +\n\
         chmod 1777 /tmp /var/tmp\n",
    );
    for step in steps {
        script.push_str(step);
        script.push('\n');
    }
    script
}

/// The base image's layers for this machine's architecture, unpacked into `root`. Returns the
/// manifest's digest.
async fn pull(root: &Path, scratch: &Path) -> Result<String, BlokError> {
    let (name, tag) = BASE_IMAGE.split_once(':').unwrap_or((BASE_IMAGE, "latest"));
    let repo = format!("library/{name}");
    let client = reqwest::Client::new();
    let token_url = format!(
        "https://auth.docker.io/token?service=registry.docker.io&scope=repository:{repo}:pull"
    );
    let token = get_json(&client, &token_url, None).await?["token"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| vm_error("the registry gave no token".to_owned()))?;
    let mut digest = tag.to_owned();
    let mut manifest = manifest(&client, &token, &repo, tag).await?;
    if let Some(entries) = manifest["manifests"].as_array() {
        digest = entries
            .iter()
            .find(|m| {
                m["platform"]["os"] == "linux" && m["platform"]["architecture"] == guest_arch()
            })
            .and_then(|m| m["digest"].as_str())
            .map(str::to_owned)
            .ok_or_else(|| vm_error(format!("{BASE_IMAGE} has no linux/{}", guest_arch())))?;
        manifest = self::manifest(&client, &token, &repo, &digest).await?;
    }
    let layers = manifest["layers"].as_array().cloned().unwrap_or_default();
    for layer in layers {
        let blob = layer["digest"].as_str().unwrap_or_default();
        unpack_layer(&client, &token, &repo, blob, root, scratch).await?;
    }
    Ok(digest)
}

async fn manifest(
    client: &reqwest::Client,
    token: &str,
    repo: &str,
    reference: &str,
) -> Result<Value, BlokError> {
    let url = format!("{REGISTRY}/v2/{repo}/manifests/{reference}");
    get_json(client, &url, Some(token)).await
}

/// Downloads one layer, checks it against its digest and unpacks it with the system's `tar`.
async fn unpack_layer(
    client: &reqwest::Client,
    token: &str,
    repo: &str,
    digest: &str,
    root: &Path,
    scratch: &Path,
) -> Result<(), BlokError> {
    let url = format!("{REGISTRY}/v2/{repo}/blobs/{digest}");
    let bytes = client
        .get(&url)
        .bearer_auth(token)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| vm_error(format!("download {digest}: {e}")))?
        .bytes()
        .await
        .map_err(|e| vm_error(format!("download {digest}: {e}")))?;
    let got = format!("sha256:{:x}", Sha256::digest(&bytes));
    if got != digest {
        return Err(vm_error(format!("layer {digest} arrived as {got}")));
    }
    untar(&bytes, &scratch.join("layer.tar.gz"), root)
}

/// Unpacks the gzipped tar `bytes` into `root` with the system's `tar`, through the file `scratch`.
pub(crate) fn untar(bytes: &[u8], scratch: &Path, root: &Path) -> Result<(), BlokError> {
    std::fs::write(scratch, bytes).map_err(|e| cli_io("save an archive", &e))?;
    let out = std::process::Command::new("tar")
        .arg("-xpzf")
        .arg(scratch)
        .arg("-C")
        .arg(root)
        .output()
        .map_err(|e| cli_io("run tar", &e))?;
    std::fs::remove_file(scratch).map_err(|e| cli_io("drop an archive", &e))?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        return Err(vm_error(format!(
            "unpacking into {}: {why}",
            root.display()
        )));
    }
    Ok(())
}

async fn get_json(
    client: &reqwest::Client,
    url: &str,
    token: Option<&str>,
) -> Result<Value, BlokError> {
    let mut request = client.get(url).header("Accept", INDEX_TYPES);
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    request
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| vm_error(format!("{url}: {e}")))?
        .json()
        .await
        .map_err(|e| vm_error(format!("{url}: {e}")))
}

/// The VM runs Linux on the host's own architecture.
fn guest_arch() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "amd64",
        other => other,
    }
}

/// `home/images`. On macOS a case-sensitive volume mounted there: a Linux tree has names that
/// differ only in case (ncurses' terminfo has `E/` and `e/`).
fn images_dir(home: &Path) -> Result<PathBuf, BlokError> {
    let dir = home.join("images");
    std::fs::create_dir_all(&dir).map_err(|e| cli_io("create the images folder", &e))?;
    if !cfg!(target_os = "macos") || is_mount_point(&dir) {
        return Ok(dir);
    }
    let volume = home.join("images.sparseimage");
    if !volume.exists() {
        hdiutil(&[
            "create",
            "-quiet",
            "-size",
            "64g",
            "-type",
            "SPARSE",
            "-fs",
            "Case-sensitive APFS",
            "-volname",
            "blok-vm",
            &volume.display().to_string(),
        ])?;
    }
    hdiutil(&[
        "attach",
        "-quiet",
        "-nobrowse",
        "-mountpoint",
        &dir.display().to_string(),
        &volume.display().to_string(),
    ])?;
    Ok(dir)
}

#[cfg(unix)]
fn is_mount_point(dir: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let parent = dir.parent().unwrap_or(dir);
    match (std::fs::metadata(dir), std::fs::metadata(parent)) {
        (Ok(inner), Ok(outer)) => inner.dev() != outer.dev(),
        _ => false,
    }
}

#[cfg(not(unix))]
fn is_mount_point(_: &Path) -> bool {
    false
}

fn hdiutil(args: &[&str]) -> Result<(), BlokError> {
    let out = std::process::Command::new("hdiutil")
        .args(args)
        .output()
        .map_err(|e| cli_io("run hdiutil", &e))?;
    if out.status.success() {
        return Ok(());
    }
    let why = String::from_utf8_lossy(&out.stderr);
    Err(vm_error(format!("hdiutil {}: {why}", args.join(" "))))
}

#[cfg(test)]
mod tests {
    use super::build_script;

    #[test]
    fn the_production_steps_run_after_the_vm_setup() {
        let script = build_script(&["apt-get update".to_owned(), "curl x | bash -".to_owned()]);
        assert!(script.starts_with("set -e\n"));
        assert!(script.ends_with("chmod 1777 /tmp /var/tmp\napt-get update\ncurl x | bash -\n"));
    }
}
