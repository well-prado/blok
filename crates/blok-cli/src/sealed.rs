//! `.blok/connections.secret.json` at rest (BLOK-7): sealed with AES-256-GCM under a key kept
//! out of the project, so a copied folder, a backup or a stray commit holds no readable secret.
//!
//! The key is `BLOK_SECRETS_KEY` (32 bytes in base64), else the file `blokctl connection seal`
//! made in `~/.blok/keys/` for this project folder. A sealed file without its key fails to load,
//! naming both places; a plain file still loads as before.

use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use blok_domain::{BlokError, ErrorCategory};
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// The `sealed` marker of a sealed file.
pub const SEALED_FORMAT: &str = "blok-sealed-v1";
const KEY_ENV: &str = "BLOK_SECRETS_KEY";
const AAD: &[u8] = b"blok:connections.secret.json";

/// Where the key of a project folder lives: `~/.blok/keys/<first 16 hex of its path's SHA-256>`.
pub fn key_path(project_dir: &Path, home: Option<&Path>) -> Option<PathBuf> {
    let canonical = project_dir.canonicalize().ok()?;
    let digest = Sha256::digest(canonical.to_string_lossy().as_bytes());
    let id = digest.iter().take(8).fold(String::new(), |mut id, b| {
        use std::fmt::Write as _;
        let _ = write!(id, "{b:02x}");
        id
    });
    Some(home?.join(".blok").join("keys").join(format!("{id}.key")))
}

fn conf(message: String) -> BlokError {
    BlokError::new(
        "sealed_secrets",
        message,
        "cli.conn",
        ErrorCategory::Configuration,
    )
}

/// A 32-byte key written in base64, or `file:<path>` naming a file that holds it (in base64, or
/// as 32 raw bytes).
pub fn decode_key(text: &str, from: &str) -> Result<[u8; 32], BlokError> {
    if let Some(path) = text.trim().strip_prefix("file:") {
        let raw = std::fs::read(path.trim())
            .map_err(|e| conf(format!("{from} names {path}, which cannot be read: {e}")))?;
        if let Ok(key) = <[u8; 32]>::try_from(raw.as_slice()) {
            return Ok(key);
        }
        let text = String::from_utf8(raw)
            .map_err(|_| conf(format!("{from}: {path} holds neither base64 nor 32 bytes.")))?;
        return decode_base64_key(text.trim(), from);
    }
    decode_base64_key(text, from)
}

fn decode_base64_key(text: &str, from: &str) -> Result<[u8; 32], BlokError> {
    let bytes = B64
        .decode(text.trim())
        .map_err(|_| conf(format!("{from} is not base64.")))?;
    <[u8; 32]>::try_from(bytes.as_slice())
        .map_err(|_| conf(format!("{from} must hold 32 bytes, base64-encoded.")))
}

/// The key, if one is set: `BLOK_SECRETS_KEY`, else the project's key file.
pub fn find_key(
    project_dir: &Path,
    env: &dyn Fn(&str) -> Option<String>,
    home: Option<&Path>,
) -> Result<Option<[u8; 32]>, BlokError> {
    if let Some(text) = env(KEY_ENV).filter(|t| !t.trim().is_empty()) {
        return decode_key(&text, KEY_ENV).map(Some);
    }
    let Some(path) = key_path(project_dir, home).filter(|p| p.is_file()) else {
        return Ok(None);
    };
    let text = std::fs::read_to_string(&path)
        .map_err(|e| conf(format!("Cannot read {}: {e}", path.display())))?;
    decode_key(&text, &path.display().to_string()).map(Some)
}

/// A new key file for the project (0600, in a 0700 folder), unless one is there already.
pub fn create_key(project_dir: &Path, home: Option<&Path>) -> Result<[u8; 32], BlokError> {
    let path = key_path(project_dir, home)
        .ok_or_else(|| conf("No home folder to keep the key in; set BLOK_SECRETS_KEY.".into()))?;
    if path.is_file() {
        let text = std::fs::read_to_string(&path)
            .map_err(|e| conf(format!("Cannot read {}: {e}", path.display())))?;
        return decode_key(&text, &path.display().to_string());
    }
    let mut key = [0_u8; 32];
    SystemRandom::new()
        .fill(&mut key)
        .map_err(|_| conf("No randomness for a new key.".into()))?;
    let io = |e: std::io::Error| conf(format!("Cannot write {}: {e}", path.display()));
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(io)?;
        restrict(dir, 0o700);
    }
    std::fs::write(&path, format!("{}\n", B64.encode(key))).map_err(io)?;
    restrict(&path, 0o600);
    Ok(key)
}

#[cfg(unix)]
fn restrict(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
}

#[cfg(not(unix))]
fn restrict(_: &Path, _: u32) {}

fn cipher(key: &[u8; 32]) -> Result<LessSafeKey, BlokError> {
    UnboundKey::new(&AES_256_GCM, key)
        .map(LessSafeKey::new)
        .map_err(|_| conf("The key cannot be used.".into()))
}

/// `plain` sealed under `key`, as the JSON text written to disk.
pub fn seal(plain: &str, key: &[u8; 32]) -> Result<String, BlokError> {
    let mut nonce = [0_u8; NONCE_LEN];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| conf("No randomness for a nonce.".into()))?;
    let mut data = plain.as_bytes().to_vec();
    cipher(key)?
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(AAD),
            &mut data,
        )
        .map_err(|_| conf("Sealing the connections failed.".into()))?;
    let file =
        json!({ "sealed": SEALED_FORMAT, "nonce": B64.encode(nonce), "data": B64.encode(data) });
    serde_json::to_string_pretty(&file)
        .map_err(|e| BlokError::unexpected(e.to_string(), "cli.conn"))
}

/// Whether a file's JSON is a sealed one.
pub fn is_sealed(file: &Value) -> bool {
    file.get("sealed").is_some()
}

/// The plain JSON text of a sealed file, with `key` (None: the error says where a key goes).
pub fn open(file: &Value, key: Option<&[u8; 32]>) -> Result<String, BlokError> {
    if file["sealed"] != SEALED_FORMAT {
        return Err(conf(format!("Unknown sealed format {}.", file["sealed"])));
    }
    let Some(key) = key else {
        return Err(conf(format!(
            ".blok/connections.secret.json is sealed: set {KEY_ENV}, or restore its key file in ~/.blok/keys/ (`blokctl connection seal` made it)."
        )));
    };
    let field = |name: &str| {
        file[name]
            .as_str()
            .and_then(|t| B64.decode(t).ok())
            .ok_or_else(|| conf(format!("The sealed file has no valid \"{name}\".")))
    };
    let nonce = <[u8; NONCE_LEN]>::try_from(field("nonce")?.as_slice())
        .map_err(|_| conf("The sealed file's nonce is not 12 bytes.".into()))?;
    let mut data = field("data")?;
    let plain = cipher(key)?
        .open_in_place(Nonce::assume_unique_for_key(nonce), Aad::from(AAD), &mut data)
        .map_err(|_| conf("The key does not open .blok/connections.secret.json (another key, or the file changed).".into()))?;
    String::from_utf8(plain.to_vec())
        .map_err(|_| conf("The sealed connections are not text.".into()))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn temp(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("blok-sealed-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_sealed_file_opens_with_its_key_only() {
        let key = [7_u8; 32];
        let text = seal("{\"connections\":{}}", &key).unwrap();
        assert!(!text.contains("connections\\\""), "{text}");
        let file: Value = serde_json::from_str(&text).unwrap();
        assert!(is_sealed(&file));
        assert_eq!(open(&file, Some(&key)).unwrap(), "{\"connections\":{}}");
        let wrong = open(&file, Some(&[8_u8; 32])).unwrap_err();
        assert!(wrong.message.contains("does not open"), "{wrong:?}");
        let none = open(&file, None).unwrap_err();
        assert!(none.message.contains("BLOK_SECRETS_KEY"), "{none:?}");
    }

    #[test]
    fn the_key_comes_from_the_env_else_from_the_home_key_file() {
        let (project, home) = (temp("project"), temp("home"));
        let no_env = |_: &str| None;
        assert!(find_key(&project, &no_env, Some(&home)).unwrap().is_none());
        let made = create_key(&project, Some(&home)).unwrap();
        assert_eq!(
            create_key(&project, Some(&home)).unwrap(),
            made,
            "kept, not replaced"
        );
        assert_eq!(
            find_key(&project, &no_env, Some(&home)).unwrap(),
            Some(made)
        );
        let env = |name: &str| (name == KEY_ENV).then(|| B64.encode([1_u8; 32]));
        assert_eq!(
            find_key(&project, &env, Some(&home)).unwrap(),
            Some([1_u8; 32])
        );
        let short = |name: &str| (name == KEY_ENV).then(|| B64.encode([1_u8; 8]));
        assert!(find_key(&project, &short, Some(&home)).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = key_path(&project, Some(&home)).unwrap();
            let bits = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(bits, 0o600);
        }
    }
}
