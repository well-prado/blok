//! How long browsers and CDNs keep the files of `public/` in production (BLOK-748). A file is kept
//! for a year only when its name changes with its content; a wrong guess would keep an old file for
//! that long, so in doubt it is checked again on every use.

use std::path::{Path, PathBuf};

use axum::http::{HeaderValue, header};
use axum::response::Response;
use serde_json::Value;

const KEPT: HeaderValue = HeaderValue::from_static("public, max-age=31536000, immutable");
const CHECKED: HeaderValue = HeaderValue::from_static("no-cache");
const NEVER: HeaderValue = HeaderValue::from_static("no-store");

/// The shortest content hash in a file name, and the length Vite writes.
const HASH: usize = 8;

/// On a response made from a file: which one, so its headers follow the file and not the address
/// (a page's address may answer with `index.html`).
#[derive(Clone)]
pub(crate) struct ServedFile(pub(crate) PathBuf);

/// The `cache-control` of an answer from `public/` (`root`). An error for a hashed name is never
/// kept: the file may be there a moment later, when every replica runs the new version.
pub(crate) async fn settle(root: PathBuf, path: &str, mut res: Response) -> Response {
    let served = res.extensions_mut().remove::<ServedFile>();
    let failed = res.status().is_client_error() || res.status().is_server_error();
    if failed {
        let name = path.rsplit('/').next().unwrap_or(path);
        if stem_of(Path::new(name)).is_some_and(|stem| ends_in_digest(stem) || ends_in_hash(stem)) {
            // What a file's own answer says (a 416) is replaced; what the app says of errors stays.
            if served.is_some() || !res.headers().contains_key(header::CACHE_CONTROL) {
                res.headers_mut().insert(header::CACHE_CONTROL, NEVER);
            }
        }
        return res;
    }
    let Some(ServedFile(file)) = served else {
        return res;
    };
    let kept = tokio::task::spawn_blocking(move || is_hashed(&root, &file))
        .await
        .unwrap_or(false);
    let value = if kept { KEPT } else { CHECKED };
    res.headers_mut().insert(header::CACHE_CONTROL, value);
    res
}

fn stem_of(file: &Path) -> Option<&str> {
    file.extension()?;
    file.file_stem()?.to_str()
}

/// Whether the name of `file` carries its content hash: a whole digest does, anywhere. For a short
/// one the build's own manifest says so when there is one, else its folder and a strict look at the
/// name.
fn is_hashed(root: &Path, file: &Path) -> bool {
    let Some(stem) = stem_of(file) else {
        return false;
    };
    if ends_in_digest(stem) {
        return true;
    }
    if !ends_in_hash(stem) {
        return false;
    }
    if let Some((out_dir, manifest)) = manifest_for(root, file) {
        let rel = file.strip_prefix(&out_dir).ok().and_then(Path::to_str);
        return rel.is_some_and(|rel| lists_hashed(&manifest, &rel.replace('\\', "/"), stem));
    }
    let in_assets = file.parent().and_then(Path::file_name);
    in_assets.is_some_and(|dir| dir == "assets") && surely_ends_in_hash(stem)
}

/// Vite's `.vite/manifest.json` of the closest folder over `file`, up to `root`, and that folder.
/// One that cannot be read lists nothing.
/// shortcut: read for each file with a hashed name; cache by mtime if it ever shows in a profile.
fn manifest_for(root: &Path, file: &Path) -> Option<(PathBuf, Value)> {
    let root = std::fs::canonicalize(root).ok()?;
    let folders = file.ancestors().skip(1);
    folders
        .take_while(|dir| dir.starts_with(&root))
        .find_map(|dir| {
            let path = dir.join(".vite/manifest.json");
            path.is_file().then(|| {
                let text = std::fs::read(&path).unwrap_or_default();
                let manifest = serde_json::from_slice(&text).unwrap_or_default();
                (dir.to_path_buf(), manifest)
            })
        })
}

/// The build wrote `rel`, and added something to the name its source has: a build set to write plain
/// names (`entryFileNames: "assets/[name].js"`) lists `user-Settings.js` too.
fn lists_hashed(manifest: &Value, rel: &str, stem: &str) -> bool {
    let has = |list: Option<&Value>| {
        list.and_then(Value::as_array)
            .is_some_and(|files| files.iter().any(|f| f == rel))
    };
    let mut entries = manifest
        .as_object()
        .into_iter()
        .flat_map(|all| all.values())
        .filter(|e| {
            e.get("file").is_some_and(|f| f == rel) || has(e.get("css")) || has(e.get("assets"))
        })
        .peekable();
    entries.peek().is_some()
        && entries.all(|e| {
            let text = |key: &str| e.get(key).and_then(Value::as_str);
            let source = text("src").and_then(|src| Path::new(src).file_stem()?.to_str());
            text("name") != Some(stem) && source != Some(stem)
        })
}

/// `<name>-<md5>` or `<name>.<md5>` in lowercase hex, as Expo's web build (Metro) writes its code,
/// styles, images and fonts.
fn ends_in_digest(stem: &str) -> bool {
    let Some((name, digest)) = stem.rsplit_once(['-', '.']) else {
        return false;
    };
    let hex = |b: u8| matches!(b, b'0'..=b'9' | b'a'..=b'f');
    !name.is_empty() && digest.len() == 32 && digest.bytes().all(hex)
}

/// `<name>-<8 or more of A-Z a-z 0-9 _ ->`, with a digit or an uppercase letter among them.
fn ends_in_hash(stem: &str) -> bool {
    stem.match_indices('-').any(|(at, _)| {
        let hash = &stem.as_bytes()[at + 1..];
        at > 0
            && hash.len() >= HASH
            && hash
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            && hash
                .iter()
                .any(|b| b.is_ascii_digit() || b.is_ascii_uppercase())
    })
}

/// With no manifest, only a hash that reads like no word, size or date: exactly 8 characters, a
/// letter among them, going between lowercase, uppercase, digits and signs at least 4 times
/// (`Bp90A-aQ`, not `Settings`, `1280x720`, `version2` or `20260115`). It misses some hashes,
/// which are then only checked on each use.
fn surely_ends_in_hash(stem: &str) -> bool {
    let kind = |b: &u8| match b {
        b'a'..=b'z' => 0,
        b'A'..=b'Z' => 1,
        b'0'..=b'9' => 2,
        _ => 3,
    };
    let Some((name, hash)) = stem
        .len()
        .checked_sub(HASH)
        .and_then(|at| stem.split_at_checked(at))
    else {
        return false;
    };
    let hash = hash.as_bytes();
    let changes = hash.windows(2).filter(|w| kind(&w[0]) != kind(&w[1]));
    name.len() > 1
        && name.ends_with('-')
        && hash.iter().any(u8::is_ascii_alphabetic)
        && changes.count() >= 4
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_alone_must_look_like_nothing_but_a_hash() {
        for hashed in [
            "index-B_4Xvezc",
            "Home-Bp90A-aQ",
            "app-3f9a1c22",
            "[id]-DxKqPwzR",
        ] {
            assert!(ends_in_hash(hashed), "{hashed}");
            assert!(surely_ends_in_hash(hashed), "{hashed}");
        }
        for plain in [
            "my-component",
            "apple-touch-icon",
            "user-Settings",
            "app-myWidget",
            "hero-1280x720",
            "guide-version2",
            "photo-20260115",
            "scan-26-01-15",
            "B_4Xvezc",
            "-B_4Xvezc",
            "",
        ] {
            assert!(!surely_ends_in_hash(plain), "{plain}");
        }
        assert!(!ends_in_hash("my-component") && !ends_in_hash("apple-touch-icon"));
    }

    #[test]
    fn a_whole_digest_is_a_hash_and_nothing_shorter() {
        let digest = "5382db2ad1a7a14605282666bc8cb06b";
        assert!(ends_in_digest(&format!("__common-{digest}")));
        assert!(ends_in_digest(&format!("Ionicons.{digest}")));
        for plain in [
            digest.to_owned(),
            format!("-{digest}"),
            format!("a-{}", &digest[1..]),
            format!("a-{}", digest.to_uppercase()),
            format!("a-{digest}0"),
            "icon-3l3v5riyuja8t".to_owned(),
        ] {
            assert!(!ends_in_digest(&plain), "{plain}");
        }
    }

    #[test]
    fn a_manifest_decides_over_the_name() {
        let manifest = serde_json::json!({
            "index.html": { "file": "assets/index-DxkqpwzR.js", "name": "index",
                "css": ["assets/index-abcDefgh.css"], "assets": ["assets/inter-Settings.woff2"] },
            "src/user-Settings.tsx": { "file": "assets/user-Settings.js", "name": "user-Settings",
                "src": "src/user-Settings.tsx" },
            "img/hero-1280x720.png": { "file": "img/hero-1280x720.png", "src": "img/hero-1280x720.png" }
        });
        let listed = |rel: &str| {
            let stem = stem_of(Path::new(rel)).unwrap();
            ends_in_hash(stem) && lists_hashed(&manifest, rel, stem)
        };
        for hashed in [
            "assets/index-DxkqpwzR.js",
            "assets/index-abcDefgh.css",
            "assets/inter-Settings.woff2",
        ] {
            assert!(listed(hashed), "{hashed}");
        }
        for plain in [
            "assets/user-Settings.js",
            "img/hero-1280x720.png",
            "assets/old-Bp90A-aQ.js",
            "index-DxkqpwzR.js",
        ] {
            assert!(!listed(plain), "{plain}");
        }
    }
}
