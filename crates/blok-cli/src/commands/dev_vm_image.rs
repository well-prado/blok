//! The root filesystems of `blokctl dev --vm`: an image of the production Dockerfile (its base, or
//! a compiled language's build-stage image), pulled from its registry, with that image's steps run
//! inside the VM (ADR 0026).

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use blok_domain::BlokError;
use reqwest::StatusCode;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::commands::dev_vm::{Vm, vm_error};
use crate::project::cli_io;

const INDEX_TYPES: &str = "application/vnd.oci.image.index.v1+json, \
     application/vnd.docker.distribution.manifest.list.v2+json, \
     application/vnd.oci.image.manifest.v1+json, \
     application/vnd.docker.distribution.manifest.v2+json";
/// Marks a finished image; it holds the base's manifest digest.
const DONE: &str = ".blok-image";
/// The image's own `ENV`, which unpacked layers do not carry: guest commands that need it (a
/// toolchain on the image's `PATH`) read it first.
pub(crate) const IMAGE_ENV: &str = "/.blok-image.env";

/// One image: `base` pulled, then `steps` run in it; `path` goes in front of the image's `PATH`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Recipe<'a> {
    pub base: &'a str,
    pub steps: &'a [String],
    pub path: Option<&'a str>,
}

/// The image of `recipe`, built once and kept in `home/images/`.
pub(crate) async fn ensure(vm: &Vm, home: &Path, recipe: Recipe<'_>) -> Result<PathBuf, BlokError> {
    let script = build_script(recipe.steps);
    let mut hash = Sha256::new();
    hash.update(format!(
        "{}\n{}\n{}\n{script}",
        recipe.base,
        guest_arch(),
        recipe.path.unwrap_or_default()
    ));
    let key = format!("{:x}", hash.finalize())[..16].to_owned();
    let images = images_dir(home)?;
    let root = images.join(&key);
    if root.join(DONE).is_file() {
        return Ok(root);
    }
    eprintln!("blok: building the dev VM image from {}, once", recipe.base);
    let partial = images.join(format!("{key}.partial"));
    if partial.exists() {
        std::fs::remove_dir_all(&partial).map_err(|e| cli_io("clear a failed image", &e))?;
    }
    std::fs::create_dir_all(&partial).map_err(|e| cli_io("create the image", &e))?;
    let pulled = pull(recipe.base, &partial, &images).await?;
    let env = image_env(&pulled.env, recipe.path);
    std::fs::write(partial.join(IMAGE_ENV.trim_start_matches('/')), env)
        .map_err(|e| cli_io("write the image's environment", &e))?;
    let work = home.join("work");
    std::fs::create_dir_all(&work).map_err(|e| cli_io("create the VM work folder", &e))?;
    vm.run(&partial, &work, &script, &images.join(format!("{key}.log")))
        .await?;
    std::fs::write(partial.join(DONE), pulled.digest).map_err(|e| cli_io("mark the image", &e))?;
    std::fs::rename(&partial, &root).map_err(|e| cli_io("finish the image", &e))?;
    Ok(root)
}

/// The steps, after what the VM needs and a container gets for free: the image's `ENV`, the files
/// back to root (the host unpacked the image as its own user), and the temp folders' sticky mode.
fn build_script(steps: &[String]) -> String {
    let mut script = format!(
        "set -e\n\
         . {IMAGE_ENV}\n\
         export DEBIAN_FRONTEND=noninteractive\n\
         find / -xdev -exec chown -h 0:0 {{}} +\n\
         chmod 1777 /tmp /var/tmp\n"
    );
    for step in steps {
        script.push_str(step);
        script.push('\n');
    }
    script
}

/// The image config's `Env` as shell exports, `path` in front of its `PATH`.
fn image_env(env: &[String], path: Option<&str>) -> String {
    let mut out = String::new();
    for entry in env {
        let Some((name, value)) = entry.split_once('=') else {
            continue;
        };
        let value = match path {
            Some(path) if name == "PATH" => format!("{path}:{value}"),
            _ => value.to_owned(),
        };
        let _ = writeln!(out, "export {name}={}", shell_quote(&value));
    }
    out
}

pub(crate) fn shell_quote(raw: &str) -> String {
    format!("'{}'", raw.replace('\'', "'\\''"))
}

/// Where an image comes from: `golang:1-trixie` is Docker Hub's `library/golang`, tag
/// `1-trixie`; `mcr.microsoft.com/dotnet/sdk:10.0` is that registry's `dotnet/sdk`.
#[derive(Debug, PartialEq, Eq)]
struct Reference {
    registry: String,
    repo: String,
    tag: String,
}

impl Reference {
    fn parse(raw: &str) -> Self {
        let (name, tag) = match raw.rsplit_once(':') {
            Some((name, tag)) if !tag.contains('/') => (name, tag),
            _ => (raw, "latest"),
        };
        let (registry, repo) = match name.split_once('/') {
            Some((host, repo)) if host.contains(['.', ':']) || host == "localhost" => {
                (host.to_owned(), repo.to_owned())
            }
            Some(_) => ("registry-1.docker.io".to_owned(), name.to_owned()),
            None => ("registry-1.docker.io".to_owned(), format!("library/{name}")),
        };
        Self {
            registry: format!("https://{registry}"),
            repo,
            tag: tag.to_owned(),
        }
    }
}

/// What a pull leaves besides the files: the manifest's digest and the image's `ENV`.
struct Pulled {
    digest: String,
    env: Vec<String>,
}

/// The layers of `reference` for this machine's architecture, unpacked into `root`.
async fn pull(reference: &str, root: &Path, scratch: &Path) -> Result<Pulled, BlokError> {
    let mut registry = Registry::new(Reference::parse(reference));
    let tag = registry.reference.tag.clone();
    let mut digest = tag.clone();
    let mut manifest = registry.json(&format!("manifests/{tag}")).await?;
    if let Some(entries) = manifest["manifests"].as_array() {
        digest = entries
            .iter()
            .find(|m| {
                m["platform"]["os"] == "linux" && m["platform"]["architecture"] == guest_arch()
            })
            .and_then(|m| m["digest"].as_str())
            .map(str::to_owned)
            .ok_or_else(|| vm_error(format!("{reference} has no linux/{}", guest_arch())))?;
        manifest = registry.json(&format!("manifests/{digest}")).await?;
    }
    let config = match manifest["config"]["digest"].as_str() {
        Some(blob) => registry.json(&format!("blobs/{blob}")).await?,
        None => Value::Null,
    };
    let env = config["config"]["Env"]
        .as_array()
        .map(|vars| {
            vars.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let layers = manifest["layers"].as_array().cloned().unwrap_or_default();
    for layer in layers {
        let blob = layer["digest"].as_str().unwrap_or_default();
        let bytes = registry.layer(blob).await?;
        unpack_layer(&bytes, &scratch.join("layer.tar"), root)?;
    }
    Ok(Pulled { digest, env })
}

/// One repository of a registry, with the token its `WWW-Authenticate` challenge asked for.
struct Registry {
    client: reqwest::Client,
    reference: Reference,
    token: Option<String>,
}

impl Registry {
    fn new(reference: Reference) -> Self {
        Self {
            client: reqwest::Client::new(),
            reference,
            token: None,
        }
    }

    /// `GET /v2/<repo>/<path>`, signing in once when the registry asks.
    async fn get(&mut self, path: &str) -> Result<reqwest::Response, BlokError> {
        let url = format!(
            "{}/v2/{}/{path}",
            self.reference.registry, self.reference.repo
        );
        let failed = |e: reqwest::Error| vm_error(format!("{url}: {e}"));
        for _ in 0..2 {
            let mut request = self.client.get(&url).header("Accept", INDEX_TYPES);
            if let Some(token) = &self.token {
                request = request.bearer_auth(token);
            }
            let response = request.send().await.map_err(failed)?;
            let challenge = response
                .headers()
                .get("www-authenticate")
                .and_then(|h| h.to_str().ok())
                .map(str::to_owned);
            match (response.status(), challenge) {
                (StatusCode::UNAUTHORIZED, Some(challenge)) if self.token.is_none() => {
                    self.token = Some(self.sign_in(&challenge).await?);
                }
                _ => return response.error_for_status().map_err(failed),
            }
        }
        Err(vm_error(format!(
            "{url}: the registry refused its own token"
        )))
    }

    async fn sign_in(&self, challenge: &str) -> Result<String, BlokError> {
        let params = challenge_params(challenge);
        let realm = params
            .iter()
            .find(|(k, _)| k == "realm")
            .map(|(_, v)| v.clone())
            .ok_or_else(|| vm_error(format!("no realm in the challenge {challenge}")))?;
        let query: Vec<(String, String)> =
            params.into_iter().filter(|(k, _)| k != "realm").collect();
        let body: Value = self
            .client
            .get(&realm)
            .query(&query)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|e| vm_error(format!("{realm}: {e}")))?
            .json()
            .await
            .map_err(|e| vm_error(format!("{realm}: {e}")))?;
        body["token"]
            .as_str()
            .or_else(|| body["access_token"].as_str())
            .map(str::to_owned)
            .ok_or_else(|| vm_error(format!("{realm} gave no token")))
    }

    async fn json(&mut self, path: &str) -> Result<Value, BlokError> {
        self.get(path)
            .await?
            .json()
            .await
            .map_err(|e| vm_error(format!("{path}: {e}")))
    }

    /// One layer, checked against its digest.
    async fn layer(&mut self, digest: &str) -> Result<Vec<u8>, BlokError> {
        let bytes = self
            .get(&format!("blobs/{digest}"))
            .await?
            .bytes()
            .await
            .map_err(|e| vm_error(format!("download {digest}: {e}")))?;
        let got = format!("sha256:{:x}", Sha256::digest(&bytes));
        if got != digest {
            return Err(vm_error(format!("layer {digest} arrived as {got}")));
        }
        Ok(bytes.to_vec())
    }
}

/// `Bearer realm="https://auth.docker.io/token",service="registry.docker.io",scope="..."` as pairs.
fn challenge_params(challenge: &str) -> Vec<(String, String)> {
    let rest = challenge
        .split_once(' ')
        .map_or(challenge, |(_, rest)| rest);
    let mut params = Vec::new();
    let mut chars = rest.chars().peekable();
    while chars.peek().is_some() {
        let key: String = chars.by_ref().take_while(|c| *c != '=').collect();
        let quoted = chars.next_if_eq(&'"').is_some();
        let value: String = if quoted {
            let value = chars.by_ref().take_while(|c| *c != '"').collect();
            chars.next_if_eq(&',');
            value
        } else {
            chars.by_ref().take_while(|c| *c != ',').collect()
        };
        params.push((key.trim().to_owned(), value));
    }
    params
}

/// Unpacks the gzipped tar `bytes` into `root` with the system's `tar`, through the file `scratch`.
pub(crate) fn untar(bytes: &[u8], scratch: &Path, root: &Path) -> Result<(), BlokError> {
    std::fs::write(scratch, bytes).map_err(|e| cli_io("save an archive", &e))?;
    let out = tar(&["-xpf"], scratch, root);
    std::fs::remove_file(scratch).map_err(|e| cli_io("drop an archive", &e))?;
    out.map(drop)
}

/// One image layer over the ones before it: its whiteouts (`.wh.<name>` deletes `<name>`,
/// `.wh..wh..opq` empties its folder) applied first, then its files, as a container runtime does.
fn unpack_layer(bytes: &[u8], scratch: &Path, root: &Path) -> Result<(), BlokError> {
    std::fs::write(scratch, bytes).map_err(|e| cli_io("save a layer", &e))?;
    let listed = tar(&["-tf"], scratch, root);
    let whiteouts: Vec<PathBuf> = listed
        .as_deref()
        .unwrap_or_default()
        .lines()
        .map(|entry| PathBuf::from(entry.trim_start_matches("./")))
        .filter(|entry| {
            entry
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with(".wh."))
        })
        .collect();
    for whiteout in &whiteouts {
        apply_whiteout(root, whiteout)?;
    }
    let extracted = listed.and_then(|_| tar(&["-xpf"], scratch, root));
    std::fs::remove_file(scratch).map_err(|e| cli_io("drop a layer", &e))?;
    extracted?;
    for whiteout in &whiteouts {
        let marker = root.join(whiteout);
        if marker.symlink_metadata().is_ok() {
            std::fs::remove_file(&marker).map_err(|e| cli_io("drop a whiteout", &e))?;
        }
    }
    Ok(())
}

fn apply_whiteout(root: &Path, whiteout: &Path) -> Result<(), BlokError> {
    let (Some(dir), Some(name)) = (whiteout.parent(), whiteout.file_name()) else {
        return Ok(());
    };
    let name = name.to_string_lossy();
    let dir = root.join(dir);
    let doomed: Vec<PathBuf> = if name == ".wh..wh..opq" {
        std::fs::read_dir(&dir)
            .map(|entries| entries.flatten().map(|e| e.path()).collect())
            .unwrap_or_default()
    } else {
        vec![dir.join(name.trim_start_matches(".wh."))]
    };
    for path in doomed {
        let removed = match path.symlink_metadata() {
            Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(&path),
            Ok(_) => std::fs::remove_file(&path),
            Err(_) => Ok(()),
        };
        removed.map_err(|e| cli_io("apply a whiteout", &e))?;
    }
    Ok(())
}

/// The system's `tar` with `flags` on `archive`, in `root`; its standard output.
fn tar(flags: &[&str], archive: &Path, root: &Path) -> Result<String, BlokError> {
    let out = std::process::Command::new("tar")
        .args(flags)
        .arg(archive)
        .arg("-C")
        .arg(root)
        .output()
        .map_err(|e| cli_io("run tar", &e))?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        return Err(vm_error(format!(
            "unpacking into {}: {why}",
            root.display()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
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
    use std::path::Path;

    use super::{Reference, build_script, challenge_params, image_env, unpack_layer};

    #[test]
    fn the_production_steps_run_after_the_vm_setup() {
        let script = build_script(&["apt-get update".to_owned(), "curl x | bash -".to_owned()]);
        assert!(
            script.starts_with("set -e\n. /.blok-image.env\n"),
            "{script}"
        );
        assert!(script.ends_with("chmod 1777 /tmp /var/tmp\napt-get update\ncurl x | bash -\n"));
    }

    #[test]
    fn every_build_image_of_deploy_init_has_a_registry() {
        let hub = |repo: &str, tag: &str| Reference {
            registry: "https://registry-1.docker.io".to_owned(),
            repo: repo.to_owned(),
            tag: tag.to_owned(),
        };
        assert_eq!(
            Reference::parse("debian:trixie-slim"),
            hub("library/debian", "trixie-slim")
        );
        assert_eq!(
            Reference::parse("golang:1-trixie"),
            hub("library/golang", "1-trixie")
        );
        assert_eq!(
            Reference::parse("eclipse-temurin:21-jdk"),
            hub("library/eclipse-temurin", "21-jdk")
        );
        assert_eq!(
            Reference::parse("someone/tool"),
            hub("someone/tool", "latest")
        );
        assert_eq!(
            Reference::parse("mcr.microsoft.com/dotnet/sdk:10.0"),
            Reference {
                registry: "https://mcr.microsoft.com".to_owned(),
                repo: "dotnet/sdk".to_owned(),
                tag: "10.0".to_owned(),
            }
        );
        assert_eq!(
            Reference::parse("localhost:5000/blok/go").registry,
            "https://localhost:5000"
        );
    }

    #[test]
    fn a_registry_challenge_names_where_to_sign_in() {
        let params = challenge_params(
            "Bearer realm=\"https://auth.docker.io/token\",service=\"registry.docker.io\",scope=\"repository:library/golang:pull\"",
        );
        let pairs: Vec<(&str, &str)> = params
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        assert_eq!(
            pairs,
            [
                ("realm", "https://auth.docker.io/token"),
                ("service", "registry.docker.io"),
                ("scope", "repository:library/golang:pull"),
            ]
        );
    }

    #[test]
    fn the_images_env_is_kept_with_the_setups_folder_first() {
        let env = image_env(
            &[
                "PATH=/opt/java/openjdk/bin:/usr/bin".to_owned(),
                "JAVA_HOME=/opt/java/openjdk".to_owned(),
                "WEIRD=it's".to_owned(),
            ],
            Some("/opt/kotlinc/bin"),
        );
        assert_eq!(
            env,
            "export PATH='/opt/kotlinc/bin:/opt/java/openjdk/bin:/usr/bin'\n\
             export JAVA_HOME='/opt/java/openjdk'\n\
             export WEIRD='it'\\''s'\n"
        );
    }

    /// A gzipped layer of `files` (`(path, contents)`), as a registry serves one.
    fn layer(scratch: &Path, name: &str, files: &[(&str, &str)]) -> Vec<u8> {
        let dir = scratch.join(name);
        for (path, contents) in files {
            let path = dir.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, contents).unwrap();
        }
        let tarball = scratch.join(format!("{name}.tar.gz"));
        let packed = std::process::Command::new("tar")
            .arg("-czf")
            .arg(&tarball)
            .arg("-C")
            .arg(&dir)
            .arg(".")
            .status()
            .unwrap();
        assert!(packed.success());
        std::fs::read(tarball).unwrap()
    }

    #[test]
    fn a_layer_deletes_what_its_whiteouts_name() {
        let scratch = std::env::temp_dir().join(format!("blok-vm-layers-{}", std::process::id()));
        let root = scratch.join("root");
        std::fs::create_dir_all(&root).unwrap();
        let first = layer(
            &scratch,
            "one",
            &[
                ("etc/keep", "1"),
                ("etc/gone", "1"),
                ("var/cache/a", "1"),
                ("var/cache/b", "1"),
            ],
        );
        let second = layer(
            &scratch,
            "two",
            &[
                ("etc/.wh.gone", ""),
                ("var/cache/.wh..wh..opq", ""),
                ("var/cache/c", "2"),
            ],
        );
        unpack_layer(&first, &scratch.join("l.tar"), &root).unwrap();
        unpack_layer(&second, &scratch.join("l.tar"), &root).unwrap();
        assert!(root.join("etc/keep").is_file());
        assert!(!root.join("etc/gone").exists());
        assert!(!root.join("etc/.wh.gone").exists());
        let mut cache: Vec<String> = std::fs::read_dir(root.join("var/cache"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        cache.sort();
        assert_eq!(cache, ["c"]);
        std::fs::remove_dir_all(scratch).unwrap();
    }
}
