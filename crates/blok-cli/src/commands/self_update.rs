//! `blokctl upgrade`, first half: replaces this `blokctl` with the newest release (or the one
//! asked for), checked against its published SHA-256 the way `install.sh` checks it.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use blok_domain::{BlokError, ErrorCategory};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::commands::release_notes::{CURRENT, Version};

const REPO: &str = "well-prado/blok";

fn fail(code: &str, message: String, category: ErrorCategory) -> BlokError {
    BlokError::new(code, message, "cli.upgrade", category)
}

/// The release binary built for this machine (`blokctl-aarch64-apple-darwin`, ...), as the
/// release workflow names it.
pub(crate) fn host_asset() -> Option<&'static str> {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some("blokctl-aarch64-apple-darwin")
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        Some("blokctl-x86_64-apple-darwin")
    } else if cfg!(all(
        target_os = "linux",
        target_env = "gnu",
        target_arch = "x86_64"
    )) {
        Some("blokctl-x86_64-unknown-linux-gnu")
    } else if cfg!(all(
        target_os = "linux",
        target_env = "gnu",
        target_arch = "aarch64"
    )) {
        Some("blokctl-aarch64-unknown-linux-gnu")
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        Some("blokctl-x86_64-pc-windows-msvc.exe")
    } else {
        None
    }
}

/// A published release that ships this machine's binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Release {
    pub tag: String,
    pub version: Version,
    pub binary_url: String,
    pub sha_url: String,
}

impl Release {
    /// The release `version`, at the URLs the release workflow uploads to.
    fn at(version: Version, asset: &str) -> Self {
        let tag = format!("v{version}");
        let binary_url = format!("https://github.com/{REPO}/releases/download/{tag}/{asset}");
        let sha_url = format!(
            "https://github.com/{REPO}/releases/download/{tag}/{}.sha256",
            asset.trim_end_matches(".exe")
        );
        Self {
            tag,
            version,
            binary_url,
            sha_url,
        }
    }
}

/// The newest release in a GitHub releases list (`/repos/../releases`) that ships `asset`;
/// drafts are left out, pre-releases count (BLOK 3 is in beta). The list's own download URLs
/// are used, so a mirror (`BLOK_RELEASES_URL`) serves its own files.
pub(crate) fn pick_latest(list: &Value, asset: &str) -> Option<Release> {
    let sha_name = format!("{}.sha256", asset.trim_end_matches(".exe"));
    list.as_array()?
        .iter()
        .filter(|r| !r.get("draft").and_then(Value::as_bool).unwrap_or(false))
        .filter_map(|r| {
            let version = Version::parse(r.get("tag_name")?.as_str()?)?;
            let binary_url = asset_url(r, asset)?;
            let mut release = Release::at(version, asset);
            release.sha_url = asset_url(r, &sha_name).unwrap_or(release.sha_url);
            release.binary_url = binary_url;
            Some(release)
        })
        .max_by(|a, b| a.version.cmp(&b.version))
}

fn asset_url(release: &Value, name: &str) -> Option<String> {
    release
        .get("assets")?
        .as_array()?
        .iter()
        .find(|a| a.get("name").and_then(Value::as_str) == Some(name))?
        .get("browser_download_url")?
        .as_str()
        .map(str::to_owned)
}

/// The release to move to: `wanted`, else the newest one on GitHub (`BLOK_RELEASES_URL` points
/// at another releases list, such as a mirror).
pub(crate) async fn resolve(
    client: &reqwest::Client,
    wanted: Option<&str>,
) -> Result<Release, BlokError> {
    let asset = host_asset().ok_or_else(|| {
        fail(
            "upgrade_unsupported_host",
            "No blokctl release binary is built for this machine; build it from source \
             (`cargo install --git https://github.com/well-prado/blok blok-cli`)."
                .to_owned(),
            ErrorCategory::Configuration,
        )
    })?;
    if let Some(raw) = wanted {
        let version = Version::parse(raw).ok_or_else(|| {
            let msg = format!("\"{raw}\" is not a BLOK version (e.g. 3.0.0-beta.8).");
            fail("invalid_version", msg, ErrorCategory::Validation)
        })?;
        return Ok(Release::at(version, asset));
    }
    let url = std::env::var("BLOK_RELEASES_URL")
        .unwrap_or_else(|_| format!("https://api.github.com/repos/{REPO}/releases?per_page=30"));
    let list: Value = serde_json::from_slice(&download(client, &url).await?).map_err(|e| {
        let msg = format!("{url} did not answer a releases list: {e}");
        fail("upgrade_unreachable", msg, ErrorCategory::Dependency)
    })?;
    pick_latest(&list, asset).ok_or_else(|| {
        let msg = format!("No release at {url} ships {asset} yet.");
        fail("upgrade_no_release", msg, ErrorCategory::NotFound)
    })
}

pub(crate) fn http_client() -> Result<reqwest::Client, BlokError> {
    reqwest::Client::builder()
        .user_agent(concat!("blokctl/", env!("CARGO_PKG_VERSION")))
        .timeout(std::time::Duration::from_mins(2))
        .build()
        .map_err(|e| BlokError::unexpected(e.to_string(), "cli.upgrade"))
}

pub(crate) async fn download(client: &reqwest::Client, url: &str) -> Result<Vec<u8>, BlokError> {
    let unreachable = |why: String| {
        let msg = format!("Could not download {url}: {why}");
        fail("upgrade_unreachable", msg, ErrorCategory::Dependency).with_remediation(
            "Check the network, or pass --to <version> (GitHub limits anonymous API calls).",
        )
    };
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|e| unreachable(e.to_string()))?;
    if !response.status().is_success() {
        return Err(unreachable(format!("HTTP {}", response.status())));
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|e| unreachable(e.to_string()))?;
    Ok(bytes.to_vec())
}

/// The release's `CHANGELOG.md`, to show its notes before installing it.
pub(crate) async fn fetch_changelog(client: &reqwest::Client, release: &Release) -> Option<String> {
    let url = format!(
        "https://raw.githubusercontent.com/{REPO}/{}/CHANGELOG.md",
        release.tag
    );
    String::from_utf8(download(client, &url).await.ok()?).ok()
}

/// Checks `bytes` against a `.sha256` file (`<hex>  <name>`).
pub(crate) fn verify_sha256(bytes: &[u8], sha_file: &str) -> Result<(), BlokError> {
    let want = sha_file.split_whitespace().next().unwrap_or("");
    let got = Sha256::digest(bytes)
        .iter()
        .fold(String::new(), |mut hex, b| {
            let _ = write!(hex, "{b:02x}");
            hex
        });
    if want.is_empty() || !got.eq_ignore_ascii_case(want) {
        return Err(fail(
            "upgrade_checksum_mismatch",
            format!("SHA-256 mismatch (expected {want}, got {got}); nothing was installed."),
            ErrorCategory::Validation,
        ));
    }
    Ok(())
}

/// The binary of `release`, whose SHA-256 is the one it was published with.
pub(crate) async fn fetched(
    client: &reqwest::Client,
    release: &Release,
) -> Result<Vec<u8>, BlokError> {
    let binary = download(client, &release.binary_url).await?;
    let sha = download(client, &release.sha_url).await?;
    verify_sha256(&binary, &String::from_utf8_lossy(&sha))?;
    Ok(binary)
}

/// Downloads `release`, checks it and puts it in place of the running `blokctl`. Returns the
/// path of the installed binary.
pub(crate) async fn install(
    client: &reqwest::Client,
    release: &Release,
) -> Result<PathBuf, BlokError> {
    let binary = fetched(client, release).await?;
    let exe = std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .map_err(|e| BlokError::unexpected(format!("current blokctl path: {e}"), "cli.upgrade"))?;
    replace_binary(&exe, &binary)?;
    Ok(exe)
}

/// Writes `bytes` beside `exe`, then swaps the two by renames (a running binary may be renamed on
/// every OS, but not overwritten on Windows); the old one is put back if the swap fails.
pub(crate) fn replace_binary(exe: &Path, bytes: &[u8]) -> Result<(), BlokError> {
    let name = exe.file_name().map_or_else(
        || "blokctl".to_owned(),
        |n| n.to_string_lossy().into_owned(),
    );
    let new = exe.with_file_name(format!("{name}.new"));
    let old = exe.with_file_name(format!("{name}.old"));
    let denied = |e: std::io::Error| {
        let msg = format!("Could not replace {}: {e}", exe.display());
        fail("upgrade_install_failed", msg, ErrorCategory::Configuration).with_remediation(
            "Run it again with write access to that folder, or reinstall: \
             curl -fsSL https://raw.githubusercontent.com/well-prado/blok/main/install.sh | sh",
        )
    };
    std::fs::write(&new, bytes).map_err(denied)?;
    make_executable(&new).map_err(denied)?;
    let _ = std::fs::remove_file(&old);
    std::fs::rename(exe, &old).map_err(denied)?;
    if let Err(e) = std::fs::rename(&new, exe) {
        let _ = std::fs::rename(&old, exe);
        return Err(denied(e));
    }
    // Windows keeps the running file locked: it is left as `.old` and replaced next time.
    let _ = std::fs::remove_file(&old);
    Ok(())
}

#[cfg(unix)]
pub(crate) fn make_executable(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
}

#[cfg(not(unix))]
pub(crate) fn make_executable(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

/// This binary's version.
pub(crate) fn current() -> Option<Version> {
    Version::parse(CURRENT)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_newest_release_with_this_binary_wins() {
        let asset = |tag: &str, name: &str| json!({ "name": name, "browser_download_url": format!("https://m/{tag}/{name}") });
        let list = json!([
            { "tag_name": "v3.0.0-beta.9", "draft": true, "assets": [asset("9", "blokctl-x")] },
            { "tag_name": "v3.0.0-beta.10", "assets": [asset("10", "other")] },
            { "tag_name": "v3.0.0-beta.7", "assets": [asset("7", "blokctl-x")] },
            { "tag_name": "v3.0.0-beta.8", "assets": [
                asset("8", "blokctl-x"), asset("8", "blokctl-x.sha256")
            ] },
            { "tag_name": "v2.5.5", "assets": [asset("2", "blokctl-x")] }
        ]);
        let release = pick_latest(&list, "blokctl-x").unwrap();
        assert_eq!(release.tag, "v3.0.0-beta.8");
        assert_eq!(release.binary_url, "https://m/8/blokctl-x");
        assert_eq!(release.sha_url, "https://m/8/blokctl-x.sha256");
        assert!(pick_latest(&json!([]), "blokctl-x").is_none());
    }

    #[test]
    fn a_windows_checksum_drops_the_exe_suffix() {
        let release = Release::at(Version::parse("3.0.0").unwrap(), "blokctl-w.exe");
        assert!(release.sha_url.ends_with("/v3.0.0/blokctl-w.sha256"));
    }

    #[test]
    fn the_checksum_must_match() {
        let sum = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
        assert!(verify_sha256(b"hello", &format!("{sum}  blokctl-x\n")).is_ok());
        let err = verify_sha256(b"hellO", sum).unwrap_err();
        assert_eq!(err.code, "upgrade_checksum_mismatch");
        assert!(verify_sha256(b"hello", "").is_err());
    }

    #[test]
    fn the_binary_is_swapped_in_place() {
        let dir = crate::commands::managed::test_dir("self-update");
        let exe = dir.join("blokctl");
        std::fs::write(&exe, b"old").unwrap();
        replace_binary(&exe, b"new").unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"new");
        assert!(!dir.join("blokctl.new").exists() && !dir.join("blokctl.old").exists());
    }
}
