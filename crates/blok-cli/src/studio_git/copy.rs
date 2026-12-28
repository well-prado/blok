//! The project as a commit of its repository has it, in a folder of this process, for
//! [`Files`] to work on as it does under `blokctl dev`. The texts stay on disk: a Studio of many
//! projects has a copy of each one that is open (BLOK-612).

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};

use blok_domain::{BlokError, ErrorCategory};
use blok_engine::releases::once_read;
use sha2::{Digest, Sha256};

use super::disk::{Blocks, Folder};
use super::refuse;
use crate::commands::studio_files::{DRAFTS, Files, LAYOUT};
use crate::project::cli_io;

/// A file larger than this is no workflow or handler.
pub(super) const FILE_MOST: u64 = 2 * 1024 * 1024;
pub(super) const ALL_MOST: u64 = 64 * 1024 * 1024;
/// Of what a commit may hold, which one change may read whole. The text of 1,000 workflows is under
/// 7 MB.
const OURS_MOST: u64 = 16 * 1024 * 1024;
/// On disk, where a short file takes a whole block, and a workflow is there twice.
pub(super) const DISK_MOST: u64 = 128 * 1024 * 1024;
/// Of the names of those files, which stay in memory.
const NAMES_MOST: usize = 2 * 1024 * 1024;
/// Of the archive's own list of files, which is read whole: about 150,000 of them.
const LIST_MOST: u32 = 16 * 1024 * 1024;
/// What one JSON file may take once read, whatever its text: a workflow of 3,000 steps takes this.
const READ_MOST: usize = 16 * 1024 * 1024;

/// What a commit of Studio may hold. A connection, a variable or a draft has no way in.
pub(super) fn is_ours(file: &str) -> bool {
    file == "blok.json"
        || file.starts_with("workflows/")
        || is_query(file)
        || file
            .strip_prefix(LAYOUT)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn is_query(file: &str) -> bool {
    let name = file.strip_prefix("queries/");
    name.and_then(|name| name.strip_suffix(".sql")).is_some()
}

/// What is read beside them: code that names a workflow stops its move.
pub(super) fn is_read(file: &str) -> bool {
    is_ours(file) || file.starts_with("nodes/")
}

/// Whether the file `file` with `text` is one Studio reads.
pub(super) fn fits(file: &str, text: &str) -> bool {
    let json = Path::new(file).extension().is_some_and(|e| e == "json");
    text.len() as u64 <= FILE_MOST && (!json || once_read(text) <= READ_MOST)
}

pub(super) fn too_large(file: &str) -> BlokError {
    let why = format!("{file} is too large for Studio. Edit it in your editor.");
    refuse("file_too_large", ErrorCategory::Validation, why)
}

fn git_too_large(why: &str) -> BlokError {
    refuse("git_too_large", ErrorCategory::Validation, why.to_owned())
}

type Hash = [u8; 32];

fn hash(text: &str) -> Hash {
    Sha256::digest(text.as_bytes()).into()
}

pub(super) struct Copy {
    pub files: Files,
    /// The project as it is now.
    now: PathBuf,
    /// The files a commit may hold, as the commit this is of has them.
    before: PathBuf,
    committed: BTreeMap<String, Hash>,
    /// Those the commit has and Studio does not read.
    left_out: BTreeSet<String>,
    /// About what it takes on disk, without the drafts.
    pub takes: u64,
    _dir: Folder,
}

/// What is left of what a copy may take.
struct Left {
    all: u64,
    ours: u64,
    names: usize,
    disk: Blocks,
}

impl Left {
    fn all() -> Self {
        Self {
            all: ALL_MOST,
            ours: OURS_MOST,
            names: NAMES_MOST,
            disk: Blocks::default(),
        }
    }

    fn take(&mut self, file: &str, bytes: usize) -> Result<(), BlokError> {
        let over = |what| git_too_large(&format!("The project's {what}."));
        self.all = (self.all.checked_sub(bytes as u64))
            .ok_or_else(|| over("workflows and nodes are over 64 MB"))?;
        let times = if is_ours(file) { 2 } else { 1 };
        for _ in 0..times {
            self.disk.add(file, bytes);
        }
        if self.disk.bytes > DISK_MOST {
            return Err(over("workflows and nodes are over 128 MB on disk"));
        }
        if !is_ours(file) {
            return Ok(());
        }
        self.ours = (self.ours.checked_sub(bytes as u64))
            .ok_or_else(|| over("workflows and their tests are over 16 MB"))?;
        // Each has a hash and a place in a map too.
        self.names = (self.names.checked_sub(file.len() + 64))
            .ok_or_else(|| over("workflows folder has too many files"))?;
        Ok(())
    }
}

/// Refuses an archive whose list of files is too long to read.
fn list_fits(zip: &mut std::fs::File) -> Result<(), BlokError> {
    const END: usize = 22;
    let io = |e: std::io::Error| cli_io("read the repository's files", &e);
    // It ends with a record, and that with a comment of up to 64 KB.
    let size = zip.seek(SeekFrom::End(0)).map_err(io)?;
    let from = size.saturating_sub(END as u64 + u64::from(u16::MAX));
    zip.seek(SeekFrom::Start(from)).map_err(io)?;
    let mut end = Vec::new();
    zip.read_to_end(&mut end).map_err(io)?;
    zip.seek(SeekFrom::Start(0)).map_err(io)?;
    let record = end.windows(END).rfind(|at| at.starts_with(b"PK\x05\x06"));
    let list = record.and_then(|at| at.get(12..16)?.try_into().ok());
    if list.is_some_and(|bytes| u32::from_le_bytes(bytes) > LIST_MOST) {
        return Err(git_too_large("The repository has too many files."));
    }
    Ok(())
}

impl Copy {
    /// `folder` is the project's in the repository, or nothing.
    pub(super) fn unpack(mut zip: std::fs::File, folder: &str) -> Result<Self, BlokError> {
        list_fits(&mut zip)?;
        let dir = Folder::new();
        let dir = dir.map_err(|e| cli_io("make a folder for the repository", &e))?;
        let broken = |e: zip::result::ZipError| {
            let why = format!("The repository's files do not open: {e}.");
            refuse("git_away", ErrorCategory::Dependency, why)
        };
        let mut zip = zip::ZipArchive::new(zip).map_err(broken)?;
        let (now, before) = (dir.at.path().join("now"), dir.at.path().join("before"));
        let mut left = Left::all();
        let (mut committed, mut left_out) = (BTreeMap::new(), BTreeSet::new());
        for index in 0..zip.len() {
            let entry = zip.by_index(index).map_err(broken)?;
            let name = entry.name().map_err(broken)?;
            let Some(file) = project_file(&name, folder).filter(|file| is_read(file)) else {
                continue;
            };
            if entry.is_dir() {
                continue;
            }
            let plain = entry.is_file() && !entry.is_symlink();
            // The size an archive says is not to be believed.
            let mut bytes = Vec::new();
            if plain && entry.size() <= FILE_MOST {
                let io = |e: std::io::Error| cli_io(&format!("unpack {file}"), &e);
                let mut some = entry.take(FILE_MOST + 1);
                some.read_to_end(&mut bytes).map_err(io)?;
            }
            left.take(&file, bytes.len())?;
            let text = String::from_utf8(bytes).ok().filter(|_| plain);
            let Some(text) = text.filter(|text| fits(&file, text)) else {
                if is_ours(&file) {
                    left_out.insert(file);
                }
                continue;
            };
            write(&now, &file, &text)?;
            if is_ours(&file) {
                write(&before, &file, &text)?;
                committed.insert(file, hash(&text));
            }
        }
        if left_out.contains("blok.json") {
            return Err(too_large("blok.json"));
        }
        if !committed.contains_key("blok.json") {
            let why = "There is no blok.json there. Say the project's folder in blok.json \"studio\": { \"git\": { \"folder\" } }.";
            return Err(refuse(
                "git_no_project",
                ErrorCategory::Configuration,
                why.into(),
            ));
        }
        Ok(Self {
            files: Files::over(&now)?,
            now,
            before,
            committed,
            left_out,
            takes: left.disk.bytes,
            _dir: dir,
        })
    }

    pub(super) fn path(&self) -> &Path {
        &self.now
    }

    /// The text files in `folder`, by their path in the project; one text in memory at a time.
    fn texts(
        &self,
        folder: &str,
    ) -> Result<impl Iterator<Item = (String, String)> + '_, BlokError> {
        let mut found = Vec::new();
        crate::project::collect_files_with_suffix(&self.now.join(folder), "", &mut found)?;
        Ok(found.into_iter().filter_map(|path| {
            let file = path.strip_prefix(&self.now).ok()?.to_str()?.to_owned();
            Some((file, std::fs::read_to_string(path).ok()?))
        }))
    }

    pub(super) fn drafts(&self) -> Result<BTreeMap<String, String>, BlokError> {
        let name = |file: String| {
            file.strip_prefix(DRAFTS)?
                .strip_prefix('/')
                .map(str::to_owned)
        };
        let all = self.texts(DRAFTS)?;
        Ok(all
            .filter_map(|(file, text)| Some((name(file)?, text)))
            .collect())
    }

    /// Refuses a file the commit has and Studio does not read, and a folder with one: whoever acts
    /// on it here would not know.
    pub(super) fn reads(&self, file: &str) -> Result<(), BlokError> {
        let inside = |one: &&String| {
            let rest = one.strip_prefix(file);
            rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        };
        let found = self.left_out.iter().find(inside);
        found.map_or(Ok(()), |one| Err(too_large(one)))
    }

    /// Each file that is not as the commit has it: its text, or nothing when it is gone.
    pub(super) fn changed(&self) -> Result<BTreeMap<String, Option<String>>, BlokError> {
        let project = std::fs::read_to_string(self.now.join("blok.json")).ok();
        let project = project.map(|text| ("blok.json".to_owned(), text));
        let now = self.texts("workflows")?.chain(self.texts(LAYOUT)?);
        let now = now.chain(self.texts("queries")?);
        let mut gone: BTreeSet<&String> = self.committed.keys().collect();
        let mut changed = BTreeMap::new();
        for (file, text) in now.chain(project) {
            gone.remove(&file);
            if self.committed.get(&file) != Some(&hash(&text)) {
                self.reads(&file)?;
                changed.insert(file, Some(text));
            }
        }
        changed.extend(gone.into_iter().map(|file| (file.clone(), None)));
        Ok(changed)
    }

    /// The commit that holds `changed` was made.
    pub(super) fn is_committed(
        &mut self,
        changed: BTreeMap<String, Option<String>>,
    ) -> Result<(), BlokError> {
        let mut disk = Blocks::default();
        for (file, text) in changed {
            if let Some(text) = text {
                disk.add(&file, text.len());
                write(&self.before, &file, &text)?;
                self.committed.insert(file, hash(&text));
            } else {
                self.committed.remove(&file);
            }
        }
        // What was there before may stay: the copy is made again when it outgrew its room.
        self.takes += disk.bytes * 2;
        Ok(())
    }

    /// The text of a file as the commit has it.
    pub(super) fn committed(&self, file: &str) -> Result<Option<String>, BlokError> {
        if !self.committed.contains_key(file) {
            return Ok(None);
        }
        let path = crate::inside::guard(&self.before, file)?;
        let text = std::fs::read_to_string(path);
        text.map(Some).map_err(|e| cli_io("read a file", &e))
    }

    /// `text` in the file, or no file.
    pub(super) fn set(&self, file: &str, text: Option<&str>) -> Result<(), BlokError> {
        if let Some(text) = text {
            return write(self.path(), file, text);
        }
        let path = crate::inside::guard(self.path(), file)?;
        match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(cli_io("drop a file", &e)),
            _ => Ok(()),
        }
    }
}

fn write(root: &Path, file: &str, text: &str) -> Result<(), BlokError> {
    crate::inside::write(root, file, text).map(drop)
}

/// The path in the project of an entry `owner-name-sha/<folder>/<path>`.
fn project_file(entry: &str, folder: &str) -> Option<String> {
    let (_, inside) = entry.split_once('/')?;
    let file = match folder {
        "" => inside,
        folder => inside.strip_prefix(folder)?.strip_prefix('/')?,
    };
    let plain = |part| matches!(part, Component::Normal(_));
    let plain = !file.contains('\\') && Path::new(file).components().all(plain);
    (plain && !file.is_empty()).then(|| file.to_owned())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::io::{Read, Write};

    use super::{Copy, fits, is_ours, list_fits, project_file};

    fn zipped(entries: &[(&str, &str)]) -> std::fs::File {
        let mut zip = zip::ZipWriter::new(tempfile::tempfile().unwrap());
        for (file, text) in entries {
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file(format!("me-shop-1a/{file}"), options)
                .unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        zip.finish().unwrap()
    }

    #[test]
    fn what_is_dense_does_not_fit_however_short_its_text() {
        let dense = format!("[{}{{}}]", "{},".repeat(30_000));
        assert!(!fits("workflows/a.json", &dense));
        assert!(fits("workflows/a.ts", &dense), "it is shown, and not read");
        assert!(!fits("nodes/a.mjs", &"a".repeat(3 * 1024 * 1024)));
    }

    #[test]
    fn a_long_list_of_files_is_not_read() {
        let mut bytes = Vec::new();
        let mut zip = zipped(&[("blok.json", "{}")]);
        list_fits(&mut zip).unwrap();
        zip.read_to_end(&mut bytes).unwrap();
        // The size of the list, in the record at the end.
        let at = bytes.len() - 22 + 12;
        bytes[at..at + 4].copy_from_slice(&(17_u32 * 1024 * 1024).to_le_bytes());
        let mut long = tempfile::tempfile().unwrap();
        long.write_all(&bytes).unwrap();
        assert_eq!(list_fits(&mut long).unwrap_err().code, "git_too_large");
    }

    #[test]
    fn workflows_take_less_of_the_copy_than_nodes() {
        let text = "a".repeat(1_900_000);
        let many = |folder: &str| {
            let names: Vec<String> = (0..10).map(|n| format!("{folder}/{n}.ts")).collect();
            let files = names.iter().map(|name| (name.as_str(), text.as_str()));
            let project = std::iter::once(("blok.json", "{}"));
            Copy::unpack(zipped(&project.chain(files).collect::<Vec<_>>()), "")
        };
        assert!(many("nodes").is_ok());
        let why = many("workflows").err().unwrap();
        assert_eq!(why.code, "git_too_large", "{}", why.message);
    }

    #[test]
    fn only_workflows_their_queries_and_drawing_and_the_project_file_go_in_a_commit() {
        for file in [
            "blok.json",
            "workflows/v1/a/a.json",
            "queries/orders/one.sql",
            "studio/layout/v1/a/a.json",
        ] {
            assert!(is_ours(file), "{file}");
        }
        for file in [
            ".blok/connections.secret.json",
            ".blok/studio/drafts/workflows/a.json",
            ".env",
            "nodes/v1/a/a.mjs",
            "studio/layouts.json",
            "workflows.json",
            "queries/orders/one.json",
            "migrations/0001_orders.sql",
        ] {
            assert!(!is_ours(file), "{file}");
        }
    }

    #[test]
    fn an_entry_outside_the_project_is_nobodys() {
        let of = |entry| project_file(entry, "services/api");
        assert_eq!(
            of("me-shop-1a/services/api/blok.json").as_deref(),
            Some("blok.json")
        );
        assert_eq!(of("me-shop-1a/services/apis/blok.json"), None);
        assert_eq!(of("me-shop-1a/services/api/../../etc/passwd"), None);
        assert_eq!(project_file("me-shop-1a//etc/passwd", ""), None);
        assert_eq!(project_file("me-shop-1a/", ""), None);
    }
}
