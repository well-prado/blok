//! The `.tar.gz` that `blokctl cloud deploy` uploads, written in Rust on every host (CLOUD-105).
//!
//! macOS `tar` adds an `AppleDouble` `._<name>` file for each file with extended attributes
//! (`com.apple.provenance`, `com.apple.quarantine`) and writes those attributes as
//! `LIBARCHIVE.xattr.*` pax records; ACR then fails to extract the context ("failed to download
//! context"). This writer emits plain ustar headers (a pax `path` record only for a path too long
//! for ustar), never reads or writes extended attributes, and leaves out `._*` and `.DS_Store`.

use std::io::Write as _;
use std::path::Path;

use blok_domain::BlokError;
use flate2::Compression;
use flate2::write::GzEncoder;

use crate::project::cli_io;

const BLOCK: usize = 512;

/// Finder and `AppleDouble` files that never belong in an upload, wherever they come from.
pub fn macos_junk(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    name == ".DS_Store" || name.starts_with("._")
}

/// The gzipped tar of `files` (paths relative to `dir`, `/`-separated), skipping macOS junk, with
/// the `texts` (path and text) that go in as given, in place of the folder's file of that path if it has one.
pub fn tar_gz(dir: &Path, files: &[String], texts: &[(&str, &str)]) -> Result<Vec<u8>, BlokError> {
    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    let given = |rel: &str| texts.iter().any(|(path, _)| *path == rel);
    for rel in files.iter().filter(|f| !macos_junk(f) && !given(f)) {
        let path = dir.join(rel);
        let data = std::fs::read(&path).map_err(|e| cli_io(&format!("read {rel}"), &e))?;
        let mode = file_mode(&path);
        let mut out = Vec::with_capacity(data.len() + 3 * BLOCK);
        append_entry(&mut out, rel, mode, &data);
        gz.write_all(&out)
            .map_err(|e| cli_io("pack the project", &e))?;
    }
    for (rel, text) in texts {
        let mut out = Vec::new();
        append_entry(&mut out, rel, 0o644, text.as_bytes());
        gz.write_all(&out)
            .map_err(|e| cli_io("pack the project", &e))?;
    }
    gz.write_all(&[0u8; 2 * BLOCK])
        .map_err(|e| cli_io("pack the project", &e))?;
    gz.finish().map_err(|e| cli_io("pack the project", &e))
}

#[cfg(unix)]
fn file_mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    let executable = std::fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o111 != 0);
    if executable { 0o755 } else { 0o644 }
}

#[cfg(not(unix))]
fn file_mode(_path: &Path) -> u32 {
    0o644
}

/// One regular file: a pax `path` record first when the name does not fit ustar, the header,
/// then the data padded to a whole block.
fn append_entry(out: &mut Vec<u8>, rel: &str, mode: u32, data: &[u8]) {
    let (prefix, name) = split_ustar(rel).unwrap_or_else(|| {
        let record = pax_record("path", rel);
        out.extend(header("", "PaxHeader", 0o644, record.len() as u64, b'x'));
        pad_into(out, record.as_bytes());
        ("", short_name(rel))
    });
    out.extend(header(prefix, name, mode, data.len() as u64, b'0'));
    pad_into(out, data);
}

fn pad_into(out: &mut Vec<u8>, data: &[u8]) {
    out.extend_from_slice(data);
    let rest = data.len() % BLOCK;
    if rest != 0 {
        out.resize(out.len() + BLOCK - rest, 0);
    }
}

/// `(prefix, name)` when `rel` fits ustar's 155 + 100 byte fields, split at a `/`.
fn split_ustar(rel: &str) -> Option<(&str, &str)> {
    if rel.len() <= 100 {
        return Some(("", rel));
    }
    rel.char_indices()
        .filter(|(_, c)| *c == '/')
        .map(|(i, _)| (&rel[..i], &rel[i + 1..]))
        .find(|(prefix, name)| prefix.len() <= 155 && !name.is_empty() && name.len() <= 100)
}

/// The last 100 bytes of `rel` (on a char boundary), for the ustar name behind a pax `path`.
fn short_name(rel: &str) -> &str {
    let mut start = rel.len().saturating_sub(100);
    while !rel.is_char_boundary(start) {
        start += 1;
    }
    &rel[start..]
}

/// A pax record `"<len> <key>=<value>\n"`, whose length counts its own digits.
fn pax_record(key: &str, value: &str) -> String {
    let body = format!(" {key}={value}\n");
    let mut len = body.len() + 1;
    while len.to_string().len() + body.len() != len {
        len += 1;
    }
    format!("{len}{body}")
}

fn header(prefix: &str, name: &str, mode: u32, size: u64, kind: u8) -> [u8; BLOCK] {
    let mut h = [0u8; BLOCK];
    put(&mut h[0..100], name.as_bytes());
    put(&mut h[100..108], format!("{mode:07o}").as_bytes());
    put(&mut h[108..116], b"0000000");
    put(&mut h[116..124], b"0000000");
    put(&mut h[124..136], format!("{size:011o}").as_bytes());
    put(&mut h[136..148], b"00000000000");
    h[148..156].fill(b' ');
    h[156] = kind;
    put(&mut h[257..263], b"ustar\0");
    put(&mut h[263..265], b"00");
    put(&mut h[345..500], prefix.as_bytes());
    let sum: u32 = h.iter().map(|b| u32::from(*b)).sum();
    put(&mut h[148..156], format!("{sum:06o}\0 ").as_bytes());
    h
}

fn put(field: &mut [u8], value: &[u8]) {
    let n = value.len().min(field.len());
    field[..n].copy_from_slice(&value[..n]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn cloud_pack_skips_macos_junk_and_writes_no_xattrs() -> Result<(), Box<dyn std::error::Error>>
    {
        let dir = std::env::temp_dir().join(format!("blok-cloud-pack-{}", std::process::id()));
        let long = format!("{}{}.json", "deep/".repeat(30), "n".repeat(120));
        let files = ["Dockerfile", "._x", ".DS_Store", "nodes/._y", long.as_str()];
        for f in files {
            let path = dir.join(f);
            std::fs::create_dir_all(path.parent().ok_or("no parent")?)?;
            std::fs::write(&path, format!("body of {f}"))?;
        }
        let list: Vec<String> = files.iter().map(|f| (*f).to_owned()).collect();
        let bytes = tar_gz(
            &dir,
            &list,
            &[
                ("client/.env.production.local", "VITE_A='1'\n"),
                ("Dockerfile", "FROM the/copy:1\n"),
            ],
        )?;
        let mut raw = Vec::new();
        std::io::Read::read_to_end(&mut flate2::read::GzDecoder::new(&bytes[..]), &mut raw)?;
        let text = String::from_utf8_lossy(&raw);
        for key in [
            "xattr",
            "com.apple",
            "LIBARCHIVE",
            "SCHILY",
            "._x",
            "DS_Store",
        ] {
            assert!(!text.contains(key), "{key} in the archive");
        }
        let tarball = dir.join("out.tar.gz");
        std::fs::write(&tarball, &bytes)?;
        let out = Command::new("tar").arg("-tzf").arg(&tarball).output()?;
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let mut names: Vec<String> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(ToOwned::to_owned)
            .collect();
        names.sort();
        let mut want = vec![
            "Dockerfile".to_owned(),
            "client/.env.production.local".to_owned(),
            long.clone(),
        ];
        want.sort();
        assert_eq!(names, want);
        let x = Command::new("tar")
            .arg("-xzOf")
            .arg(&tarball)
            .arg(&long)
            .output()?;
        assert_eq!(
            String::from_utf8_lossy(&x.stdout),
            format!("body of {long}")
        );
        assert!(text.contains("FROM the/copy:1") && !text.contains("body of Dockerfile"));
        std::fs::remove_dir_all(&dir)?;
        Ok(())
    }

    #[test]
    fn cloud_pack_pax_record_counts_its_own_length() {
        let record = pax_record("path", "a/b");
        assert_eq!(record, "12 path=a/b\n");
        assert_eq!(record.len(), 12);
    }
}
