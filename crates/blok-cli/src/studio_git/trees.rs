//! Git's folders and commits: what differs between two, two sets of changes joined, and a commit
//! made of a few changed files. Only names are looked at, never the text of a file.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use blok_domain::{BlokError, ErrorCategory};

use super::pack::{Kind, NewObject, Oid, Store};
use super::refuse;

/// Files that differ, or folders gone through: more is no change made in Studio.
const MOST: usize = 5000;
/// Of all that one look goes through, for a server that names the same folder again and again
/// (BLOK-721): folders, what they have, their bytes, and the files that are listed.
const FOLDERS_MOST: usize = MOST * 4;
const ENTRIES_MOST: usize = 150_000;
const BYTES_MOST: usize = 16 * 1024 * 1024;
const FILES_MOST: usize = 50_000;
/// Of the paths made of their names.
const PATHS_MOST: usize = 8 * 1024 * 1024;
/// Of the commits one is made of, and of those of a whole history (BLOK-724).
const PARENTS_MOST: usize = 100;
const ALL_PARENTS_MOST: usize = 500_000;
/// Of a commit's words that are kept, in bytes: its first line, and who made it.
const TITLE_MOST: usize = 300;
const NAME_MOST: usize = 100;
/// Folders in folders.
const DEEP: usize = 100;
const FILE: &[u8] = b"100644";
const FOLDER: &[u8] = b"40000";
const LINK: &[u8] = b"120000";
const OTHER_REPOSITORY: &[u8] = b"160000";

/// What a folder has under a name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Entry {
    mode: Vec<u8>,
    pub name: Oid,
}

impl Entry {
    pub(super) fn is_folder(&self) -> bool {
        self.mode == FOLDER
    }

    /// A text or a program, and not a link or another repository.
    pub(super) fn is_plain(&self) -> bool {
        !self.is_folder() && self.mode != LINK && self.mode != OTHER_REPOSITORY
    }
}

type Folder = BTreeMap<Vec<u8>, Entry>;

/// A file as each side has it.
#[derive(Debug)]
pub(super) struct Changed {
    pub path: String,
    pub before: Option<Entry>,
    pub after: Option<Entry>,
}

fn broken() -> BlokError {
    let why = "The repository's folders do not read as Git's.";
    refuse("git_away", ErrorCategory::Dependency, why.to_owned())
}

fn too_many() -> BlokError {
    let why = "There are too many files in the repository, or too many changed, for Studio.";
    refuse("git_too_large", ErrorCategory::Validation, why.to_owned())
}

/// What a folder has, up to `most`.
fn read_folder(body: &[u8], most: &mut usize) -> Result<Folder, BlokError> {
    let (mut left, mut folder) = (body, Folder::new());
    while !left.is_empty() {
        Left::take(most, 1)?;
        let (name, entry, rest) = read_entry(left).ok_or_else(broken)?;
        folder.insert(name.to_vec(), entry);
        left = rest;
    }
    Ok(folder)
}

/// The first entry of a folder, its name, and what comes after it.
fn read_entry(left: &[u8]) -> Option<(&[u8], Entry, &[u8])> {
    let space = left.iter().position(|byte| *byte == b' ')?;
    let end = left.iter().position(|byte| *byte == 0)?;
    let entry = Entry {
        mode: left.get(..space)?.to_vec(),
        name: Oid(left.get(end + 1..end + 21)?.try_into().ok()?),
    };
    Some((left.get(space + 1..end)?, entry, left.get(end + 21..)?))
}

/// Git has them in order of name, where a folder's ends with `/`.
fn write_folder(folder: &Folder) -> NewObject {
    let mut entries: Vec<_> = folder.iter().collect();
    entries.sort_by_cached_key(|(name, entry)| {
        let mut key = (*name).clone();
        if entry.is_folder() {
            key.push(b'/');
        }
        key
    });
    let mut body = Vec::new();
    for (name, entry) in entries {
        body.extend_from_slice(&entry.mode);
        body.push(b' ');
        body.extend_from_slice(name);
        body.push(0);
        body.extend_from_slice(&entry.name.0);
    }
    NewObject::new(Kind::Tree, body)
}

/// A commit, as much of it as is needed.
#[derive(Debug, Clone)]
pub(super) struct Commit {
    pub name: Oid,
    pub tree: Oid,
    pub parents: Vec<Oid>,
    pub by: String,
    pub at: i64,
    /// The first line of its message.
    pub title: String,
}

/// The first `most` bytes of `words`, or a little less.
fn cut(words: &[u8], most: usize) -> String {
    let some = String::from_utf8_lossy(words.get(..most).unwrap_or(words));
    some.trim_end_matches('\u{fffd}').chars().collect()
}

fn read_commit(name: Oid, body: &[u8]) -> Option<Commit> {
    let mut lines = body.split(|byte| *byte == b'\n');
    let (mut tree, mut parents, mut by, mut at) = (None, Vec::new(), String::new(), None);
    let named = |oid: &[u8]| std::str::from_utf8(oid).ok().and_then(Oid::read);
    for line in lines.by_ref().take_while(|line| !line.is_empty()) {
        if let Some(oid) = line.strip_prefix(b"tree ") {
            tree = tree.or(Some(named(oid)?));
        } else if let Some(oid) = line.strip_prefix(b"parent ") {
            parents.push(named(oid)?);
            if parents.len() > PARENTS_MOST {
                return None;
            }
        } else if let Some(author) = line.strip_prefix(b"author ").filter(|_| at.is_none()) {
            // `Ana <ana@example.com> 1766880000 -0300`
            let end = author.iter().position(|byte| *byte == b'<');
            by = cut(
                author.get(..end.unwrap_or(author.len()))?.trim_ascii(),
                NAME_MOST,
            );
            let when = author.rsplit(|byte| *byte == b' ').nth(1);
            let when = when.and_then(|when| std::str::from_utf8(when).ok());
            at = Some(when.and_then(|when| when.parse().ok()).unwrap_or_default());
        }
    }
    parents.shrink_to_fit();
    Some(Commit {
        name,
        tree: tree?,
        parents,
        by,
        at: at.unwrap_or_default(),
        title: cut(lines.next().unwrap_or_default(), TITLE_MOST),
    })
}

pub(super) fn commit(store: &Store, name: Oid) -> Result<Commit, BlokError> {
    let body = store.get(name, Kind::Commit);
    body.and_then(|body| read_commit(name, &body))
        .ok_or_else(broken)
}

/// Every commit in `store`.
pub(super) fn history(store: &Store) -> Result<HashMap<Oid, Commit>, BlokError> {
    let (mut known, mut left) = (HashMap::new(), ALL_PARENTS_MOST);
    for name in store.names(Kind::Commit) {
        let one = commit(store, name)?;
        Left::take(&mut left, one.parents.len())?;
        known.insert(name, one);
    }
    Ok(known)
}

/// What one branch has that another does not.
pub(super) struct Apart<'a> {
    /// The commit both come from.
    pub from: Oid,
    /// Its commits, the oldest first.
    pub ahead: Vec<&'a Commit>,
}

/// Compares two branches by as much of their history as `known` has; `None` when they do not meet
/// in it.
pub(super) fn apart(known: &HashMap<Oid, Commit>, base: Oid, studio: Oid) -> Option<Apart<'_>> {
    let mut of_base = HashSet::new();
    let mut next = vec![base];
    while let Some(name) = next.pop() {
        if of_base.insert(name) {
            next.extend(known.get(&name).into_iter().flat_map(|one| &one.parents));
        }
    }
    let (mut seen, mut met, mut ahead) = (HashSet::new(), BTreeSet::new(), Vec::new());
    let mut next = VecDeque::from([studio]);
    while let Some(name) = next.pop_front() {
        if !seen.insert(name) {
            continue;
        }
        if of_base.contains(&name) {
            met.insert(name);
        } else if let Some(one) = known.get(&name) {
            ahead.push(one);
            next.extend(&one.parents);
        }
    }
    // Where Studio's branch took the other in, it met it twice: the later one counts. A commit is
    // never before itself, so one walk tells all that are before another.
    let (mut older, mut next) = (HashSet::new(), Vec::from_iter(met.iter().copied()));
    while let Some(one) = next.pop() {
        let parents = known.get(&one).into_iter().flat_map(|one| &one.parents);
        next.extend(parents.filter(|parent| older.insert(**parent)));
    }
    let last = met.iter().copied().filter(|name| !older.contains(name));
    let from = last.max_by_key(|name| known.get(name).map(|one| one.at))?;
    ahead.reverse();
    Some(Apart { from, ahead })
}

/// The folders of a repository that came with [`super::wire::Part::Trees`].
pub(super) struct Trees<'a> {
    pub store: &'a Store,
    /// The folders that were made, to be sent.
    pub made: Vec<NewObject>,
    left: Left,
}

/// What a look may still go through.
struct Left {
    folders: usize,
    entries: usize,
    bytes: usize,
    paths: usize,
}

impl Left {
    fn take(of: &mut usize, some: usize) -> Result<(), BlokError> {
        *of = of.checked_sub(some).ok_or_else(too_many)?;
        Ok(())
    }

    /// The path `name` under `under`.
    fn path(&mut self, under: &str, name: &str) -> Result<String, BlokError> {
        Self::take(&mut self.paths, under.len() + name.len())?;
        Ok(format!("{under}{name}"))
    }
}

/// The two sides changed the same file.
#[derive(Debug)]
pub(super) struct Conflict;

impl<'a> Trees<'a> {
    pub(super) fn new(store: &'a Store) -> Self {
        Self {
            store,
            made: Vec::new(),
            left: Left {
                folders: FOLDERS_MOST,
                entries: ENTRIES_MOST,
                bytes: BYTES_MOST,
                paths: PATHS_MOST,
            },
        }
    }

    fn folder(&mut self, name: Option<Oid>) -> Result<Folder, BlokError> {
        let Some(name) = name else {
            return Ok(Folder::new());
        };
        Left::take(&mut self.left.folders, 1)?;
        let made = self.made.iter().find(|one| one.name == name);
        let body = match made {
            Some(one) => Some(one.body().to_vec()),
            None => self.store.get(name, Kind::Tree),
        };
        let body = body.ok_or_else(broken)?;
        Left::take(&mut self.left.bytes, body.len())?;
        read_folder(&body, &mut self.left.entries)
    }

    /// The entry `path` of the folder `root`.
    pub(super) fn find(&mut self, root: Oid, path: &str) -> Result<Option<Entry>, BlokError> {
        let mut at = Entry {
            mode: FOLDER.to_vec(),
            name: root,
        };
        for part in path.split('/').filter(|part| !part.is_empty()) {
            if !at.is_folder() {
                return Ok(None);
            }
            let folder = self.folder(Some(at.name))?;
            let Some(entry) = folder.get(part.as_bytes()) else {
                return Ok(None);
            };
            at = entry.clone();
        }
        Ok(Some(at))
    }

    /// Every file under `root` whose path `wanted` takes, by that path; it is asked of folders
    /// too, with a `/` at the end.
    pub(super) fn files(
        &mut self,
        root: Oid,
        wanted: &dyn Fn(&str) -> bool,
    ) -> Result<Vec<(String, Entry)>, BlokError> {
        let (mut files, mut next) = (Vec::new(), vec![(String::new(), root)]);
        while let Some((under, folder)) = next.pop() {
            for (name, entry) in self.folder(Some(folder))? {
                // No path of a project has such a name.
                let Ok(name) = String::from_utf8(name) else {
                    continue;
                };
                let path = self.left.path(&under, &name)?;
                if entry.is_folder() {
                    let path = format!("{path}/");
                    if wanted(&path) && path.matches('/').count() <= DEEP {
                        next.push((path, entry.name));
                    }
                } else if wanted(&path) {
                    files.push((path, entry));
                    if files.len() > FILES_MOST {
                        return Err(too_many());
                    }
                }
            }
        }
        files.sort_by(|(a, _), (b, _)| a.cmp(b));
        Ok(files)
    }

    /// The files that are not the same under `before` and `after`.
    pub(super) fn changed(&mut self, before: Oid, after: Oid) -> Result<Vec<Changed>, BlokError> {
        let mut all = Vec::new();
        let mut next = vec![(String::new(), Some(before), Some(after))];
        while let Some((under, before, after)) = next.pop() {
            if under.matches('/').count() > DEEP {
                return Err(too_many());
            }
            let (mut old, mut new) = (self.folder(before)?, self.folder(after)?);
            let names: BTreeSet<Vec<u8>> = old.keys().chain(new.keys()).cloned().collect();
            for name in names {
                let (before, after) = (old.remove(&name), new.remove(&name));
                if before == after {
                    continue;
                }
                let path = self.left.path(&under, &String::from_utf8_lossy(&name))?;
                let folder = |one: &Option<Entry>| {
                    let folder = one.as_ref().filter(|one| one.is_folder());
                    folder.map(|one| one.name)
                };
                let folders = (folder(&before), folder(&after));
                if folders != (None, None) {
                    next.push((format!("{path}/"), folders.0, folders.1));
                }
                let file = |one: Option<Entry>| one.filter(|one| !one.is_folder());
                let (before, after) = (file(before), file(after));
                if before.is_some() || after.is_some() {
                    all.push(Changed {
                        path,
                        before,
                        after,
                    });
                }
                if all.len() > MOST {
                    return Err(too_many());
                }
            }
        }
        all.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(all)
    }

    /// Keeps a new folder, unless it is there already; `None` for an empty one, which Git has not.
    fn keep(&mut self, folder: &Folder) -> Option<Oid> {
        if folder.is_empty() {
            return None;
        }
        let made = write_folder(folder);
        let name = made.name;
        if self.store.get(name, Kind::Tree).is_none() {
            self.made.push(made);
        }
        Some(name)
    }

    /// The folder `root` with `files`: each a new text, or nothing for one that goes.
    pub(super) fn with(
        &mut self,
        root: Oid,
        files: &BTreeMap<String, Option<Oid>>,
    ) -> Result<Oid, BlokError> {
        let files = files.iter().map(|(path, text)| (path.as_str(), *text));
        let made = self.put(Some(root), &files.collect::<Vec<_>>())?;
        Ok(made.unwrap_or_else(|| self.nothing()))
    }

    /// A repository with nothing in it has an empty folder.
    fn nothing(&mut self) -> Oid {
        let none = write_folder(&Folder::new());
        let name = none.name;
        self.made.push(none);
        name
    }

    fn put(
        &mut self,
        root: Option<Oid>,
        files: &[(&str, Option<Oid>)],
    ) -> Result<Option<Oid>, BlokError> {
        let mut folder = self.folder(root)?;
        let mut inside: BTreeMap<&str, Vec<(&str, Option<Oid>)>> = BTreeMap::new();
        for &(path, text) in files {
            if let Some((name, rest)) = path.split_once('/') {
                inside.entry(name).or_default().push((rest, text));
                continue;
            }
            let old = folder.remove(path.as_bytes());
            if let Some(name) = text {
                // A program stays one.
                let mode = old.filter(Entry::is_plain).map(|old| old.mode);
                let mode = mode.unwrap_or_else(|| FILE.to_vec());
                folder.insert(path.as_bytes().to_vec(), Entry { mode, name });
            }
        }
        for (name, files) in inside {
            let old = folder.remove(name.as_bytes());
            let old = old.filter(Entry::is_folder).map(|old| old.name);
            if let Some(made) = self.put(old, &files)? {
                let mode = FOLDER.to_vec();
                folder.insert(name.as_bytes().to_vec(), Entry { mode, name: made });
            }
        }
        Ok(self.keep(&folder))
    }

    /// What both `ours` and `theirs` made of `from`, a file at a time.
    pub(super) fn joined(
        &mut self,
        from: Oid,
        ours: Oid,
        theirs: Oid,
    ) -> Result<Result<Oid, Conflict>, BlokError> {
        Ok(match self.both(Some(from), Some(ours), Some(theirs), 0)? {
            Ok(Some(made)) => Ok(made),
            Ok(None) => Ok(self.nothing()),
            Err(Conflict) => Err(Conflict),
        })
    }

    fn both(
        &mut self,
        from: Option<Oid>,
        ours: Option<Oid>,
        theirs: Option<Oid>,
        deep: usize,
    ) -> Result<Result<Option<Oid>, Conflict>, BlokError> {
        if deep > DEEP {
            return Err(too_many());
        }
        let mut was = self.folder(from)?;
        let (mut ours, mut theirs) = (self.folder(ours)?, self.folder(theirs)?);
        let names: BTreeSet<Vec<u8>> = ours.keys().chain(theirs.keys()).cloned().collect();
        let mut made = Folder::new();
        for name in names {
            let was = was.remove(&name);
            let (our, their) = (ours.remove(&name), theirs.remove(&name));
            let stays = match (our, their) {
                (our, their) if our == their || their == was => our,
                (our, their) if our == was => their,
                (Some(our), Some(their)) if our.is_folder() && their.is_folder() => {
                    let was = was.filter(Entry::is_folder).map(|was| was.name);
                    match self.both(was, Some(our.name), Some(their.name), deep + 1)? {
                        Ok(folder) => folder.map(|name| Entry { name, ..our }),
                        Err(Conflict) => return Ok(Err(Conflict)),
                    }
                }
                // Two texts, or one that changed and the other took away.
                _ => return Ok(Err(Conflict)),
            };
            if let Some(stays) = stays {
                made.insert(name, stays);
            }
        }
        Ok(Ok(self.keep(&made)))
    }
}

/// A commit of the folder `tree`, by `who` at `now` (seconds).
pub(super) fn new_commit(
    tree: Oid,
    parents: &[Oid],
    (who, now): (&str, i64),
    message: &str,
) -> NewObject {
    // The address is nobody's: a name is all a key has.
    let by = format!("{who} <studio@blok.invalid> {now} +0000");
    let mut lines = vec![format!("tree {tree}")];
    lines.extend(parents.iter().map(|one| format!("parent {one}")));
    lines.push(format!("author {by}\ncommitter {by}\n\n{message}"));
    let body = lines.join("\n");
    NewObject::new(Kind::Commit, body.into_bytes())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::io::{Seek, Write};

    use super::super::pack::{Waiting, Work, write};
    use super::*;

    fn opened(file: std::fs::File) -> Store {
        let waiting = Waiting::default();
        Store::read(file, Work::new(None, waiting.0.clone())).unwrap()
    }

    type Files<'a> = &'a [(&'a str, &'a str)];

    fn blob(text: &str) -> Oid {
        NewObject::new(Kind::Blob, text.as_bytes().to_vec()).name
    }

    /// The folder of each of `sides`, as a server sends them: without a text.
    fn sent(sides: &[Files<'_>]) -> (Store, Vec<Oid>) {
        let none = Store::empty().unwrap();
        let (mut roots, mut all) = (Vec::new(), BTreeMap::new());
        for files in sides {
            let mut trees = Trees::new(&none);
            let files: Vec<_> = files
                .iter()
                .map(|(at, text)| (*at, Some(blob(text))))
                .collect();
            roots.push(trees.put(None, &files).unwrap().unwrap());
            all.extend(
                trees
                    .made
                    .into_iter()
                    .map(|one| (one.name.to_string(), one)),
            );
        }
        let all: Vec<_> = all.into_values().collect();
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&write(&all).unwrap()).unwrap();
        file.rewind().unwrap();
        (opened(file), roots)
    }

    fn list(trees: &mut Trees<'_>, root: Oid) -> Vec<(String, Oid)> {
        let files = trees.files(root, &|_| true).unwrap();
        files.into_iter().map(|(at, one)| (at, one.name)).collect()
    }

    fn joined(from: Files<'_>, ours: Files<'_>, theirs: Files<'_>, made: Option<Files<'_>>) {
        let (store, roots) = sent(&[from, ours, theirs]);
        let mut trees = Trees::new(&store);
        let done = trees.joined(roots[0], roots[1], roots[2]).unwrap();
        let done = done.ok().map(|root| list(&mut trees, root));
        let named = |files: Files<'_>| -> Vec<(String, Oid)> {
            let named = files
                .iter()
                .map(|(at, text)| ((*at).to_owned(), blob(text)));
            named.collect()
        };
        assert_eq!(done, made.map(named), "{ours:?} and {theirs:?}");
    }

    #[test]
    fn two_sides_are_joined_a_file_at_a_time() {
        let from: Files<'_> = &[("a/x", "1"), ("a/y", "1"), ("b", "1")];
        // Each another file, one new, one gone.
        let ours: Files<'_> = &[("a/x", "2"), ("a/y", "1"), ("b", "1"), ("c/new", "1")];
        joined(
            from,
            ours,
            &[("a/x", "1"), ("a/y", "3")],
            Some(&[("a/x", "2"), ("a/y", "3"), ("c/new", "1")]),
        );
        // The same change twice is one.
        joined(from, &[("b", "2")], &[("b", "2")], Some(&[("b", "2")]));
        // The same file, each in its way; and one that changed while it went.
        joined(from, ours, &[("a/x", "3"), ("a/y", "1"), ("b", "1")], None);
        joined(from, ours, &[("b", "1")], None);
        // Two new ones under one name, and a file where the other has a folder.
        joined(
            from,
            ours,
            &[("a/x", "1"), ("a/y", "1"), ("b", "1"), ("c", "1")],
            None,
        );
        // Nothing is left when each took away the rest.
        let all: Files<'_> = &[("a", "1"), ("b", "1")];
        joined(all, &[("a", "1")], &[("b", "1")], Some(&[]));
    }

    #[test]
    fn a_folder_changes_only_where_a_file_does() {
        let (store, roots) = sent(&[&[("a/b/one", "1"), ("a/two", "1"), ("a.txt", "1")]]);
        let mut trees = Trees::new(&store);
        let put = |at: &str, text: Option<&str>| (at.to_owned(), text.map(blob));
        let same = trees
            .with(roots[0], &BTreeMap::from([put("a/two", Some("1"))]))
            .unwrap();
        assert_eq!((same, trees.made.len()), (roots[0], 0));

        let files = [
            put("a/b/one", None),
            put("a/two", Some("2")),
            put("n/w", Some("1")),
        ];
        let made = trees.with(roots[0], &BTreeMap::from(files)).unwrap();
        let now = [("a.txt", "1"), ("a/two", "2"), ("n/w", "1")];
        let now = now.map(|(at, text)| (at.to_owned(), blob(text)));
        assert_eq!(list(&mut trees, made), now);
        // The empty `a/b` went too.
        assert_eq!(trees.find(made, "a/b").unwrap(), None);
        let changed = trees.changed(roots[0], made).unwrap();
        let changed: Vec<_> = changed
            .iter()
            .map(|one| (one.path.as_str(), one.before.is_some(), one.after.is_some()))
            .collect();
        let is = [
            ("a/b/one", true, false),
            ("a/two", true, true),
            ("n/w", false, true),
        ];
        assert_eq!(changed, is);
    }

    #[test]
    fn what_is_ahead_is_told_from_where_two_branches_part() {
        let name = |n: u8| Oid([n; 20]);
        let history = |all: &[(u8, &[u8])]| -> HashMap<Oid, Commit> {
            let one = |(n, parents): &(u8, &[u8])| Commit {
                name: name(*n),
                tree: name(0),
                parents: parents.iter().map(|n| name(*n)).collect(),
                by: String::new(),
                at: i64::from(*n),
                title: String::new(),
            };
            all.iter()
                .map(|one_of| (name(one_of.0), one(one_of)))
                .collect()
        };
        let told = |known: &HashMap<Oid, Commit>, base: u8, studio: u8| {
            let apart = apart(known, name(base), name(studio))?;
            let ahead = apart
                .ahead
                .iter()
                .map(|one| one.name.0[0])
                .collect::<Vec<_>>();
            Some((apart.from.0[0], ahead))
        };
        // 1 - 2 ------ 5       the branch that is deployed
        //      \ 3 - 4 - 6 - 7  Studio's, which took 5 in at 6
        let known = history(&[
            (1, &[]),
            (2, &[1]),
            (3, &[2]),
            (4, &[3]),
            (5, &[2]),
            (6, &[4, 5]),
            (7, &[6]),
        ]);
        assert_eq!(told(&known, 5, 4), Some((2, vec![3, 4])));
        assert_eq!(told(&known, 5, 7), Some((5, vec![3, 4, 6, 7])));
        assert_eq!(told(&known, 5, 5), Some((5, vec![])));
        assert_eq!(told(&known, 7, 5), Some((5, vec![])));
        // Where they part is further back than what was read.
        assert_eq!(told(&history(&[(5, &[2]), (4, &[3])]), 5, 4), None);
    }
}
