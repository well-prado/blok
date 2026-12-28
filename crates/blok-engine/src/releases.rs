//! What the project was at each release (BLOK-449): `serve` writes its workflows, contracts and
//! the hashes of its files into the project database when they are not the last ones it wrote, so
//! Studio shows, compares and gives back what ran before, also a workflow in Rust or TypeScript
//! with no compiler at hand. A release keeps only what changed since the one before it, and one
//! text is kept once.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;

use blok_domain::{BlokError, ErrorCategory};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::ports::{SqlGateway, SqlResult, SqlStatement};
use crate::stdlib_db::{cell, statement};

type Row = Map<String, Value>;

/// Two replicas that start together write one release: the second finds it on its next look.
const TRIES: usize = 3;

const LAST: &str = "SELECT number, hash FROM blok_releases ORDER BY number DESC LIMIT 1";
const PART: &str =
    "INSERT INTO blok_release_parts (hash, body) VALUES ($1, $2) ON CONFLICT (hash) DO NOTHING";
const ITEM: &str = "INSERT INTO blok_release_items (kind, id, number, change, hash, about)
    VALUES ($1, $2, $3, $4, $5, $6)";
const RELEASE: &str =
    "INSERT INTO blok_releases (number, hash, at_ms, about) VALUES ($1, $2, $3, $4)";
/// Each thing as release `$1` had it: its last change until then.
const STATE: &str = "SELECT i.kind, i.id, i.number, i.hash, i.about FROM blok_release_items i
    WHERE i.change <> 'removed' AND i.number = (SELECT MAX(j.number) FROM blok_release_items j
        WHERE j.kind = i.kind AND j.id = i.id AND j.number <= $1)
    ORDER BY i.kind, i.id";
/// The same with what is read of each thing alone, [`PAGE`] of them after `$2` and `$3`.
const WHOLE: &str =
    "SELECT i.kind, i.id, i.number, i.hash, i.about, p.body FROM blok_release_items i
    LEFT JOIN blok_release_parts p ON p.hash = i.hash
    WHERE i.change <> 'removed' AND i.number = (SELECT MAX(j.number) FROM blok_release_items j
        WHERE j.kind = i.kind AND j.id = i.id AND j.number <= $1)
        AND (i.kind, i.id) > ($2, $3)
    ORDER BY i.kind, i.id LIMIT $4";
/// A process that looks takes only so much of one answer (BLOK-598).
const PAGE: usize = 50;
/// How much text [`WHOLE`] would bring, and of how many things.
const SIZE: &str = "SELECT CAST(COALESCE(SUM(LENGTH(i.about) + COALESCE(LENGTH(p.body), 0)), 0)
    AS BIGINT) AS n, COUNT(*) AS things FROM blok_release_items i LEFT JOIN blok_release_parts p ON p.hash = i.hash
    WHERE i.change <> 'removed' AND i.number = (SELECT MAX(j.number) FROM blok_release_items j
        WHERE j.kind = i.kind AND j.id = i.id AND j.number <= $1)";
/// The text of 1,000 workflows is under 7 MB. The tables are in a database its owner writes to, and
/// who reads them shows other projects too.
const SIZE_MAX: i64 = 8 * 1024 * 1024;
/// About what a release takes once read, which can be far more than its text; 1,000 workflows of 20
/// steps take 91 MB.
const READ_MAX: usize = 160 * 1024 * 1024;
/// What one thing takes beside its texts once read, and as the row it came in.
const THING: usize = 256;
const ROW: usize = 640;
/// The most that is kept of the rows, not read yet: what waits to be read is in memory too.
const ROWS_MAX: usize = 40 * 1024 * 1024;
/// The error of a release over those.
pub const TOO_LARGE: &str = "release_too_large";
const LIST: &str = "SELECT number, at_ms, about FROM blok_releases
    WHERE number < $1 ORDER BY number DESC LIMIT $2";
const COUNTS: &str = "SELECT number, kind, change, COUNT(*) AS n FROM blok_release_items
    WHERE number BETWEEN $1 AND $2 GROUP BY number, kind, change";
const HISTORY: &str = "SELECT r.number, r.at_ms, r.about, i.change FROM blok_release_items i
    JOIN blok_releases r ON r.number = i.number
    WHERE i.kind = $1 AND i.id = $2 ORDER BY r.number DESC LIMIT $3";
/// The thing `$2` of kind `$1` as release `$3` had it.
const READ: &str = "SELECT i.change, i.about, p.body FROM blok_release_items i
    LEFT JOIN blok_release_parts p ON p.hash = i.hash
    WHERE i.kind = $1 AND i.id = $2 AND i.number <= $3 ORDER BY i.number DESC LIMIT 1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PartKind {
    Workflow,
    Node,
    /// Another file of the project: that it changed and, of the few that are read, its text.
    File,
}

impl PartKind {
    const ALL: [Self; 3] = [Self::Workflow, Self::Node, Self::File];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Workflow => "workflow",
            Self::Node => "node",
            Self::File => "file",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == text)
    }
}

/// One thing of a project.
#[derive(Debug, Clone, PartialEq)]
pub struct Part {
    pub kind: PartKind,
    /// A workflow's or a node's id, or a file's path.
    pub id: String,
    /// What a list needs of it, small: its file, its language, the hash of its code. It changed
    /// when this did.
    pub about: Value,
    /// What is read of it alone; `None` for most files.
    pub body: Option<Value>,
}

/// Who made a release, and of what.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ReleaseAbout {
    /// blok.json `version`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The BLOK release that ran it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blok: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// The commit's author, by name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Release {
    pub number: i64,
    pub at_ms: i64,
    #[serde(flatten)]
    pub about: ReleaseAbout,
    /// How many of each kind were added, removed or changed: `{ "workflow": { "added": 1 } }`.
    pub changes: BTreeMap<PartKind, BTreeMap<String, i64>>,
}

/// A release that changed one thing.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    pub number: i64,
    pub at_ms: i64,
    #[serde(flatten)]
    pub about: ReleaseAbout,
    /// `added`, `removed` or `changed`.
    pub change: String,
}

/// What a release had, without the bodies.
#[derive(Debug, Clone, PartialEq)]
pub struct Kept {
    pub kind: PartKind,
    pub id: String,
    /// The release that last changed it.
    pub since: i64,
    pub hash: String,
    pub about: Value,
}

/// How much a release is, as its database says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    /// The letters of all its text.
    pub text: u64,
    pub things: u64,
}

/// The text of a release, which came from the database and is not read yet: reading it takes many
/// times its memory, and waits for nobody.
pub struct Unread(Vec<Row>);

impl std::fmt::Debug for Unread {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Unread({} things)", self.0.len())
    }
}

impl Unread {
    /// Each thing with its body, null where none is kept.
    pub fn read(self) -> impl Iterator<Item = (Kept, Value)> {
        self.0.into_iter().filter_map(|row| {
            // A text over the size a process that looks takes reads as one string (BLOK-598).
            let body: Option<Value> = serde_json::from_str(&text(&row, "body")).ok();
            let body = body.filter(Value::is_object).unwrap_or_default();
            Some((kept(&row)?, body))
        })
    }
}

pub struct Releases {
    sql: Arc<dyn SqlGateway>,
}

impl std::fmt::Debug for Releases {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Releases").finish_non_exhaustive()
    }
}

/// A part with what the database keeps of it.
struct Written<'a> {
    part: &'a Part,
    hash: String,
    about: String,
    body: Option<String>,
}

impl<'a> Written<'a> {
    fn of(part: &'a Part) -> Self {
        let about = part.about.to_string();
        let body = part.body.as_ref().map(Value::to_string);
        let hash = digest(&[&about, body.as_deref().unwrap_or_default()]);
        Self {
            part,
            hash,
            about,
            body,
        }
    }
}

fn digest(texts: &[&str]) -> String {
    let mut hash = Sha256::new();
    for text in texts {
        hash.update((text.len() as u64).to_be_bytes());
        hash.update(text.as_bytes());
    }
    let mut hex = String::with_capacity(64);
    for byte in hash.finalize() {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

impl Releases {
    pub fn new(sql: Arc<dyn SqlGateway>) -> Self {
        Self { sql }
    }

    /// Writes the project `parts` make as a new release, unless it is the last one; its number.
    pub async fn record(
        &self,
        about: &ReleaseAbout,
        parts: &[Part],
        now_ms: i64,
    ) -> Result<Option<i64>, BlokError> {
        let written: Vec<Written<'_>> = parts.iter().map(Written::of).collect();
        // What the project is, whoever published it; another BLOK runs it another way.
        let mut texts = vec![about.blok.as_deref().unwrap_or_default()];
        for one in &written {
            texts.extend([one.part.kind.as_str(), &one.part.id, &one.hash]);
        }
        let whole = digest(&texts);
        let mut left = TRIES;
        loop {
            let last = self.rows(LAST, Vec::new()).await?;
            let hash = last.first().and_then(|row| row.get("hash"));
            if hash.and_then(Value::as_str) == Some(&whole) {
                return Ok(None);
            }
            let number = last.first().and_then(|row| cell(row, "number"));
            let next = number.unwrap_or(0) + 1;
            let said = serde_json::to_string(about).unwrap_or_default();
            let release = vec![json!(next), json!(whole), json!(now_ms), json!(said)];
            let mut write = vec![statement(RELEASE, release)];
            write.extend(changes(&self.state(next - 1).await?, &written, next));
            left -= 1;
            match self.sql.run(&write).await {
                Ok(_) => return Ok(Some(next)),
                Err(_) if left > 0 => {}
                Err(err) => return Err(err),
            }
        }
    }

    /// The releases before `before`, the newest first.
    pub async fn list(&self, before: i64, limit: i64) -> Result<Vec<Release>, BlokError> {
        let rows = self.rows(LIST, vec![json!(before), json!(limit)]).await?;
        let mut found: Vec<Release> = rows
            .iter()
            .map(|row| Release {
                number: cell(row, "number").unwrap_or_default(),
                at_ms: cell(row, "at_ms").unwrap_or_default(),
                about: about(row),
                changes: BTreeMap::new(),
            })
            .collect();
        let (Some(newest), Some(oldest)) = (found.first(), found.last()) else {
            return Ok(found);
        };
        let range = vec![json!(oldest.number), json!(newest.number)];
        for row in self.rows(COUNTS, range).await? {
            let number = cell(&row, "number");
            let kind = PartKind::parse(&text(&row, "kind"));
            let release = found.iter_mut().find(|one| Some(one.number) == number);
            if let (Some(release), Some(kind)) = (release, kind) {
                let count = cell(&row, "n").unwrap_or_default();
                let of = release.changes.entry(kind).or_default();
                of.insert(text(&row, "change"), count);
            }
        }
        Ok(found)
    }

    /// Everything release `number` had.
    pub async fn state(&self, number: i64) -> Result<Vec<Kept>, BlokError> {
        let rows = self.rows(STATE, vec![json!(number)]).await?;
        Ok(rows.iter().filter_map(kept).collect())
    }

    /// The number of the last release; `None` before the first.
    pub async fn newest(&self) -> Result<Option<i64>, BlokError> {
        let last = self.rows(LAST, Vec::new()).await?;
        Ok(last.first().and_then(|row| cell(row, "number")))
    }

    /// How much release `number` is; an error where that is too much to read.
    pub async fn size(&self, number: i64) -> Result<Size, BlokError> {
        let size = self.rows(SIZE, vec![json!(number)]).await?;
        let of = |key| size.first().and_then(|row| cell(row, key));
        if of("n").is_none_or(|text| text > SIZE_MAX) {
            return Err(too_large());
        }
        let count = |key| u64::try_from(of(key).unwrap_or_default()).unwrap_or_default();
        Ok(Size {
            text: count("n"),
            things: count("things"),
        })
    }

    /// The project as release `number` had it, which is of `size`; an error once there is more, or
    /// reading it would take over `most` bytes. The database may be somebody else's, and tell
    /// another size than it has (BLOK-735).
    pub async fn whole(&self, number: i64, size: Size, most: usize) -> Result<Unread, BlokError> {
        let (mut all, mut takes, mut letters, mut kept) = (Vec::new(), 0, 0, 0);
        let mut after = (String::new(), String::new());
        loop {
            let of = vec![json!(number), json!(after.0), json!(after.1), json!(PAGE)];
            let rows = self.rows(WHOLE, of).await?;
            takes += rows.iter().map(row_once_read).sum::<usize>();
            letters += rows.iter().map(row_letters).sum::<u64>();
            kept += rows.iter().map(row_kept).sum::<usize>();
            if takes > most.min(READ_MAX) || letters > size.text || kept > ROWS_MAX {
                return Err(too_large());
            }
            let last = rows.last().filter(|_| rows.len() == PAGE);
            let next = last.map(|last| (text(last, "kind"), text(last, "id")));
            all.extend(rows);
            match next {
                Some(next) => after = next,
                None => return Ok(Unread(all)),
            }
        }
    }

    /// The releases that changed the thing `id`, the newest first.
    pub async fn history(
        &self,
        kind: PartKind,
        id: &str,
        limit: i64,
    ) -> Result<Vec<Change>, BlokError> {
        let of = vec![json!(kind.as_str()), json!(id), json!(limit)];
        let rows = self.rows(HISTORY, of).await?;
        let change = |row: &Row| Change {
            number: cell(row, "number").unwrap_or_default(),
            at_ms: cell(row, "at_ms").unwrap_or_default(),
            about: about(row),
            change: text(row, "change"),
        };
        Ok(rows.iter().map(change).collect())
    }

    /// What the thing `id` was in release `number`; `None` when that release did not have it.
    pub async fn read(
        &self,
        kind: PartKind,
        id: &str,
        number: i64,
    ) -> Result<Option<Value>, BlokError> {
        let of = vec![json!(kind.as_str()), json!(id), json!(number)];
        let rows = self.rows(READ, of).await?;
        let there = rows.first().filter(|row| text(row, "change") != "removed");
        Ok(there.map(|row| {
            let read = |key: &str| serde_json::from_str(&text(row, key)).unwrap_or(Value::Null);
            let (mut whole, body) = (read("about"), read("body"));
            if let (Value::Object(whole), Value::Object(body)) = (&mut whole, body) {
                whole.extend(body);
            }
            whole
        }))
    }

    async fn rows(&self, sql: &str, params: Vec<Value>) -> Result<Vec<Row>, BlokError> {
        let done = self.sql.run(&[statement(sql, params)]).await?;
        let rows = done.into_iter().flat_map(|result: SqlResult| result.rows);
        Ok(rows.collect())
    }
}

/// The rows that take the project from `before` to `now`, as release `number`.
fn changes(before: &[Kept], now: &[Written<'_>], number: i64) -> Vec<SqlStatement> {
    let known = |kept: &Kept| ((kept.kind, kept.id.clone()), kept.hash.clone());
    let mut left: BTreeMap<(PartKind, String), String> = before.iter().map(known).collect();
    let mut out = Vec::new();
    for one in now {
        let part = one.part;
        let was = left.remove(&(part.kind, part.id.clone()));
        if was.as_ref() == Some(&one.hash) {
            continue;
        }
        if let Some(body) = &one.body {
            out.push(statement(PART, vec![json!(one.hash), json!(body)]));
        }
        let change = if was.is_some() { "changed" } else { "added" };
        let of = json!([
            part.kind.as_str(),
            part.id,
            number,
            change,
            one.hash,
            one.about
        ]);
        out.push(statement(ITEM, of.as_array().cloned().unwrap_or_default()));
    }
    for (kind, id) in left.into_keys() {
        let of = json!([kind.as_str(), id, number, "removed", "", "{}"]);
        out.push(statement(ITEM, of.as_array().cloned().unwrap_or_default()));
    }
    out
}

fn kept(row: &Row) -> Option<Kept> {
    Some(Kept {
        kind: PartKind::parse(&text(row, "kind"))?,
        id: text(row, "id"),
        since: cell(row, "number")?,
        hash: text(row, "hash"),
        about: serde_json::from_str(&text(row, "about")).unwrap_or_default(),
    })
}

fn too_large() -> BlokError {
    let message = "The last release is too large to show.";
    BlokError::new(TOO_LARGE, message, "releases", ErrorCategory::Conflict)
}

/// About the memory the JSON `text` takes: an object has a map of its own.
#[must_use]
pub fn once_read(text: &str) -> usize {
    let extra = |byte: u8| match byte {
        b'{' => 600,
        b',' | b'[' => 32,
        _ => 0,
    };
    text.len() + text.bytes().map(extra).sum::<usize>()
}

/// About what a thing of a release takes, with all that is kept of it.
fn row_once_read(row: &Row) -> usize {
    let read = |value: &Value| value.as_str().map_or(0, once_read);
    THING + row.values().map(read).sum::<usize>()
}

/// The letters [`SIZE`] counts of a thing.
fn row_letters(row: &Row) -> u64 {
    let of = |key| row.get(key).and_then(Value::as_str);
    let count = |key| of(key).map_or(0, |text| text.chars().count());
    u64::try_from(count("about") + count("body")).unwrap_or(u64::MAX)
}

/// What a row takes as it came.
fn row_kept(row: &Row) -> usize {
    let texts = row.values().filter_map(Value::as_str);
    ROW + texts.map(str::len).sum::<usize>()
}

fn text(row: &Row, key: &str) -> String {
    let text = row.get(key).and_then(Value::as_str);
    text.unwrap_or_default().to_owned()
}

fn about(row: &Row) -> ReleaseAbout {
    serde_json::from_str(&text(row, "about")).unwrap_or_default()
}
