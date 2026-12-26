//! The apps' console lines, kept on this host (CLOUD-491): Podman writes each instance's output to a
//! file under `live/<app>/`, which outlives its container, and every few seconds what is new goes to a
//! `blok-logs` store of the app. So a line is found after a deploy, a restart or a sleep, for
//! [`DAYS`] days and as long as the disk budget lasts. The control plane asks for a page with a log
//! request ([`HistoryQuery`]).

use std::collections::{BTreeSet, HashMap};
use std::fs::File;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use blok_cloud_core::types::{HistoryQuery, HostConfig, LogStoreStatus};
use blok_logs::{Config, Error as StoreError, Limits, LogLine, LogStore, Query};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::fsutil::{private_dir, write_secret};
use crate::{AgentError, Result, note, valid_id};

/// Days a line is kept, today apart.
pub const DAYS: u32 = 7;
/// Between two readings of the live files.
const EVERY: Duration = Duration::from_secs(5);
const LIMITS_EVERY: Duration = Duration::from_mins(1);
/// The most the stores of all apps take of the disk.
const MOST_BYTES: u64 = 10 << 30;
/// Read from a file at once.
const CHUNK: u64 = 4 << 20;
/// A line longer than this is stored in parts.
const LONGEST: usize = 64 << 10;
/// The file of an instance that is gone waits this long for its last lines.
const LINGER: Duration = Duration::from_mins(2);
/// Lines read from the store at once, and in one request: a rare word is looked for page after page.
const SCAN: usize = 5_000;
const SCAN_PAGES: usize = 20;
/// The most lines one page has.
const MOST_LINES: usize = 1_000;

/// One line of a page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryLine {
    pub at: String,
    /// The instance that wrote it.
    pub replica: String,
    pub stream: String,
    pub text: String,
}

/// The newest lines of the period that match, oldest first. `until`: nothing before that time was
/// looked at, so the page before this one ends there; `None` when this page reached the start.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryPage {
    pub lines: Vec<HistoryLine>,
    pub until: Option<String>,
}

/// How far a live file was read. Another inode is a new file: Podman starts one when it is full.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Mark {
    inode: u64,
    offset: u64,
}

/// The live files and the stores.
#[derive(Debug)]
pub struct History {
    live: PathBuf,
    marks_file: PathBuf,
    store: LogStore,
    marks: Mutex<HashMap<String, Mark>>,
    status: Mutex<LogStoreStatus>,
}

impl History {
    /// The history under `dir`, with at most a tenth of its disk (and [`MOST_BYTES`]).
    pub fn open(dir: &Path) -> Result<Self> {
        let disk = crate::sysinfo::disk_gb(dir.parent().unwrap_or(dir)) << 30;
        let cap = if disk == 0 {
            MOST_BYTES
        } else {
            MOST_BYTES.min(disk / 10)
        };
        Self::with_cap(dir, cap)
    }

    /// Same, with a disk budget for all apps together.
    pub fn with_cap(dir: &Path, cap_bytes: u64) -> Result<Self> {
        private_dir(dir)?;
        let live = live_dir(dir);
        private_dir(&live)?;
        let marks_file = dir.join("read.json");
        // Unreadable, the live files are read again from their start: twice stored beats never.
        let marks = std::fs::read(&marks_file)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let mut config = Config::new(dir.join("store"));
        config.writer_heap_bytes = 15_000_000;
        config.segment_bytes = 16 << 20;
        let store = LogStore::open(config).map_err(store_err)?;
        let status = LogStoreStatus {
            days: DAYS,
            cap_bytes,
            used_bytes: 0,
        };
        Ok(Self {
            live,
            marks_file,
            store,
            marks: Mutex::new(marks),
            status: Mutex::new(status),
        })
    }

    /// What the inventory says of it.
    pub fn status(&self) -> LogStoreStatus {
        *self.status.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Reads the live files forever; `config` says which instances are still here.
    pub async fn run(self: Arc<Self>, config: watch::Receiver<Option<HostConfig>>) {
        let mut limits: Option<Instant> = None;
        let mut said = String::new();
        loop {
            let here = config.borrow().as_ref().map(instances);
            let due = limits.is_none_or(|t| t.elapsed() >= LIMITS_EVERY);
            let history = Arc::clone(&self);
            let pass = tokio::task::spawn_blocking(move || {
                history.collect(here.as_ref())?;
                if due { history.trim() } else { Ok(()) }
            });
            let error = match pass.await {
                Ok(Ok(())) => String::new(),
                Ok(Err(e)) => e.to_string(),
                Err(e) => e.to_string(),
            };
            if !error.is_empty() && error != said {
                note(&format!("log history: {error}"));
            }
            said = error;
            if due {
                limits = Some(Instant::now());
            }
            tokio::time::sleep(EVERY).await;
        }
    }

    /// One pass over the live files: what is new is stored and can be searched after it. The file of an
    /// instance not in `here` goes once it was read to the end and nothing writes to it any more.
    pub fn collect(&self, here: Option<&BTreeSet<String>>) -> Result<()> {
        let mut failed = None;
        for (app, instance, path) in live_files(&self.live)? {
            let read = self.read_file(&app, &instance, &path);
            let gone = here.is_some_and(|ids| !ids.contains(&instance)) && idle(&path);
            match read {
                Ok(()) if gone => self.forget(&app, &instance, &path)?,
                Ok(()) => {}
                Err(e) => failed = Some(e),
            }
            self.store.index_pending(&app).map_err(store_err)?;
        }
        failed.map_or(Ok(()), Err)
    }

    /// Deletes what is too old, or over the budget, which the apps share evenly.
    pub fn trim(&self) -> Result<()> {
        let apps = self.store.team_names().map_err(store_err)?;
        let share = self.status().cap_bytes / u64::try_from(apps.len().max(1)).unwrap_or(1);
        let limits = Limits {
            retention_days: DAYS,
            disk_cap_bytes: share,
        };
        let mut used = 0;
        for app in &apps {
            self.store.set_limits(app, limits).map_err(store_err)?;
            self.store.enforce_limits(app).map_err(store_err)?;
            used += self.store.disk_usage(app).map_err(store_err)?;
        }
        let mut status = self.status.lock().unwrap_or_else(PoisonError::into_inner);
        status.used_bytes = used;
        Ok(())
    }

    fn mark(&self, key: &str) -> Mark {
        let marks = self.marks.lock().unwrap_or_else(PoisonError::into_inner);
        marks.get(key).copied().unwrap_or_default()
    }

    /// Kept on disk after the lines are: a crash in between stores one chunk twice, and loses none.
    fn set_mark(&self, key: String, mark: Option<Mark>) -> Result<()> {
        let mut marks = self.marks.lock().unwrap_or_else(PoisonError::into_inner);
        match mark {
            Some(mark) => marks.insert(key, mark),
            None => marks.remove(&key),
        };
        write_secret(&self.marks_file, &serde_json::to_vec(&*marks)?)
    }

    fn forget(&self, app: &str, instance: &str, path: &Path) -> Result<()> {
        std::fs::remove_file(path)?;
        self.set_mark(format!("{app}/{instance}"), None)
    }

    fn read_file(&self, app: &str, instance: &str, path: &Path) -> Result<()> {
        let key = format!("{app}/{instance}");
        let mut file = File::open(path)?;
        let meta = file.metadata()?;
        let mut mark = self.mark(&key);
        if mark.inode != meta.ino() || mark.offset > meta.len() {
            mark = Mark {
                inode: meta.ino(),
                offset: 0,
            };
        }
        while mark.offset < meta.len() {
            file.seek(SeekFrom::Start(mark.offset))?;
            let mut bytes = Vec::new();
            file.by_ref().take(CHUNK).read_to_end(&mut bytes)?;
            let (lines, used) = parse(&bytes, instance);
            if used == 0 {
                return Ok(()); // a line under way: the next pass reads it whole
            }
            match self.store.ingest(app, &lines) {
                // Over its budget with only today left: what it writes now is not kept.
                Ok(_) | Err(StoreError::OverDiskCap { .. }) => {}
                Err(e) => return Err(store_err(e)),
            }
            mark.offset += u64::try_from(used).unwrap_or(0);
            self.set_mark(key.clone(), Some(mark))?;
        }
        Ok(())
    }

    /// The page `query` asks for.
    pub fn page(&self, query: &HistoryQuery) -> Result<HistoryPage> {
        let from = nanos(&query.from)?;
        let mut to = nanos(&query.to)?;
        let limit = usize::try_from(query.limit)
            .unwrap_or(MOST_LINES)
            .clamp(1, MOST_LINES);
        let words = query.q.to_lowercase();
        let wanted =
            |l: &LogLine| words.is_empty() || l.message.to_lowercase().contains(words.as_str());
        let mut found: Vec<LogLine> = Vec::new();
        let mut until = None;
        for _ in 0..SCAN_PAGES {
            let levels: &[&str] = if query.warn { &["warn", "error"] } else { &[] };
            let search = Query {
                levels: levels.iter().map(|l| (*l).to_owned()).collect(),
                start_ns: Some(from),
                end_ns: Some(to),
                limit: SCAN,
                ..Query::default()
            };
            let hits = self.store.search(&query.app, &search).map_err(store_err)?;
            let mut lines: Vec<LogLine> = hits.into_iter().map(|h| h.line).collect();
            until = cut(&mut lines, SCAN);
            found.extend(lines.into_iter().filter(|l| wanted(l)));
            if found.len() >= limit {
                until = cut(&mut found, limit).or(until);
                break;
            }
            match until {
                Some(before) => to = before,
                None => break,
            }
        }
        found.reverse();
        Ok(HistoryPage {
            lines: found.into_iter().map(line_of).collect(),
            until: until.map(rfc3339),
        })
    }
}

/// Where the live files of the history under `dir` are.
pub fn live_dir(dir: &Path) -> PathBuf {
    dir.join("live")
}

/// The live file of an instance.
pub fn live_file(live: &Path, app: &str, instance: &str) -> PathBuf {
    live.join(app).join(format!("{instance}.log"))
}

/// Every live file: its app, its instance and its path.
pub fn live_files(live: &Path) -> Result<Vec<(String, String, PathBuf)>> {
    let mut all = Vec::new();
    let apps = match std::fs::read_dir(live) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(all),
        other => other?,
    };
    for app in apps {
        let app = app?;
        let name = app.file_name().to_string_lossy().into_owned();
        if !valid_id(&name) || !app.file_type()?.is_dir() {
            continue;
        }
        for file in std::fs::read_dir(app.path())? {
            let path = file?.path();
            let file_name = path.file_name().map(|n| n.to_string_lossy().into_owned());
            let instance = file_name.as_deref().and_then(|n| n.strip_suffix(".log"));
            if let Some(instance) = instance.filter(|id| valid_id(id)) {
                all.push((name.clone(), instance.to_owned(), path.clone()));
            }
        }
    }
    all.sort();
    Ok(all)
}

fn instances(config: &HostConfig) -> BTreeSet<String> {
    config.instances.iter().map(|i| i.id.clone()).collect()
}

/// Nothing wrote to it for [`LINGER`].
fn idle(path: &Path) -> bool {
    let written = std::fs::metadata(path).and_then(|m| m.modified());
    written.is_ok_and(|at| {
        SystemTime::now()
            .duration_since(at)
            .is_ok_and(|d| d >= LINGER)
    })
}

/// Leaves at most `limit` of the lines (newest first) and answers the time they were cut at, if they
/// were. The lines of the oldest time may go on past the limit, so they wait for the next page, unless
/// all are of that one time.
fn cut(lines: &mut Vec<LogLine>, limit: usize) -> Option<i64> {
    if lines.len() < limit {
        return None;
    }
    lines.truncate(limit);
    let oldest = lines.last()?.time_ns;
    let whole = lines.partition_point(|l| l.time_ns > oldest);
    if whole > 0 {
        lines.truncate(whole);
    }
    lines.last().map(|l| l.time_ns)
}

/// The whole lines in `bytes` (`<time> <stream> <F|P> <text>`, where `P` is a part of a longer one) and
/// the bytes they take. A line of the other stream may come between two parts.
fn parse(bytes: &[u8], instance: &str) -> (Vec<LogLine>, usize) {
    let mut lines = Vec::new();
    let (mut used, mut whole_lines) = (0, 0);
    let mut at = 0;
    let mut parts_of: [String; 2] = Default::default();
    while let Some(len) = bytes[at..].iter().position(|b| *b == b'\n') {
        let row = String::from_utf8_lossy(&bytes[at..at + len]).into_owned();
        at += len + 1;
        let mut parts = row.splitn(4, ' ');
        let (time, stream) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
        let whole = parts.next() != Some("P");
        let text = &mut parts_of[usize::from(stream == "stderr")];
        text.push_str(parts.next().unwrap_or(""));
        if !whole && text.len() < LONGEST {
            continue;
        }
        let message = std::mem::take(text);
        if parts_of.iter().all(String::is_empty) {
            used = at;
            whole_lines = lines.len() + 1;
        }
        lines.push(nanos(time).ok().map(|time_ns| LogLine {
            time_ns,
            level: level_of(&message).to_owned(),
            message,
            replica: instance.to_owned(),
            source: stream.to_owned(),
            ..LogLine::default()
        }));
    }
    lines.truncate(whole_lines);
    (lines.into_iter().flatten().collect(), used)
}

/// A line's level, by the panel's own rule: its JSON `level`, or the first level word in it; else info.
fn level_of(text: &str) -> &'static str {
    const WORDS: [&str; 8] = [
        "TRACE", "DEBUG", "INFO", "WARN", "WARNING", "ERROR", "FATAL", "PANIC",
    ];
    let json = text
        .starts_with('{')
        .then(|| serde_json::from_str::<serde_json::Value>(text).ok())
        .flatten();
    let said = json.and_then(|v| Some(v.get("level")?.as_str()?.to_ascii_lowercase()));
    let word = said.filter(|w| !w.is_empty()).or_else(|| {
        text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .find(|w| WORDS.contains(w))
            .map(str::to_ascii_lowercase)
    });
    match word.as_deref() {
        Some("error" | "fatal" | "panic") => "error",
        Some(w) if w.starts_with("warn") => "warn",
        Some("debug" | "trace") => "debug",
        _ => "info",
    }
}

fn line_of(line: LogLine) -> HistoryLine {
    HistoryLine {
        at: rfc3339(line.time_ns),
        replica: line.replica,
        stream: line.source,
        text: line.message,
    }
}

fn nanos(time: &str) -> Result<i64> {
    DateTime::parse_from_rfc3339(time)
        .ok()
        .and_then(|t| t.timestamp_nanos_opt())
        .ok_or_else(|| AgentError::Invalid(format!("{time:?} is not a time")))
}

fn rfc3339(ns: i64) -> String {
    DateTime::<Utc>::from_timestamp_nanos(ns).to_rfc3339_opts(SecondsFormat::Nanos, true)
}

#[allow(clippy::needless_pass_by_value)] // for map_err
fn store_err(e: StoreError) -> AgentError {
    AgentError::Runtime(format!("log store: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

    fn write(history: &History, instance: &str, text: &str) -> std::io::Result<PathBuf> {
        use std::io::Write as _;
        let path = live_file(&history.live, "shop", instance);
        std::fs::create_dir_all(history.live.join("shop"))?;
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)?
            .write_all(text.as_bytes())?;
        Ok(path)
    }

    /// `minutes` ago, as Podman writes it on a host in São Paulo.
    fn ago(minutes: i64) -> String {
        let zone = chrono::FixedOffset::west_opt(3 * 3600);
        let at = Utc::now() - chrono::Duration::minutes(minutes);
        zone.map(|z| at.with_timezone(&z).to_rfc3339())
            .unwrap_or_default()
    }

    fn query(q: &str, warn: bool, limit: u32, to: Option<String>) -> HistoryQuery {
        let now = Utc::now();
        HistoryQuery {
            app: "shop".into(),
            from: rfc3339(
                (now - chrono::Duration::days(7))
                    .timestamp_nanos_opt()
                    .unwrap_or(0),
            ),
            to: to.unwrap_or_else(|| now.to_rfc3339()),
            q: q.into(),
            warn,
            limit,
        }
    }

    fn texts(page: &HistoryPage) -> Vec<&str> {
        page.lines.iter().map(|l| l.text.as_str()).collect()
    }

    #[test]
    fn lines_outlive_the_instance_that_wrote_them() -> TestResult {
        let dir = tempfile::tempdir()?;
        let history = History::with_cap(dir.path(), 1 << 30)?;
        let first = format!("{} stdout F served by rel_1\n", ago(30));
        let old = write(&history, "ins_1", &first)?;
        history.collect(None)?;
        // The deploy: ins_1 leaves the config, ins_2 comes. A line under way waits for its end.
        write(
            &history,
            "ins_1",
            &format!("{} stderr F ERROR last words\n", ago(20)),
        )?;
        write(&history, "ins_2", &format!("{} stdout P served ", ago(10)))?;
        let here = BTreeSet::from(["ins_2".to_owned()]);
        history.collect(Some(&here))?;
        assert!(old.exists(), "its last lines may still come");
        write(
            &history,
            "ins_2",
            &format!("\n{} stdout F by rel_2\n", ago(9)),
        )?;
        let long_ago = SystemTime::now() - LINGER * 2;
        File::options()
            .append(true)
            .open(&old)?
            .set_modified(long_ago)?;
        history.collect(Some(&here))?;
        assert!(!old.exists());

        // Another agent process reads the same store, and nothing twice.
        drop(history);
        let history = History::with_cap(dir.path(), 1 << 30)?;
        history.collect(Some(&here))?;
        let page = history.page(&query("", false, 300, None))?;
        let all = ["served by rel_1", "ERROR last words", "served by rel_2"];
        assert_eq!(texts(&page), all);
        assert_eq!(page.until, None);
        assert_eq!(page.lines[1].replica, "ins_1");
        assert_eq!(page.lines[1].stream, "stderr");
        // Filters: any case, and the panel's own levels.
        assert_eq!(
            texts(&history.page(&query("SERVED", false, 300, None))?).len(),
            2
        );
        assert_eq!(texts(&history.page(&query("", true, 300, None))?), [all[1]]);
        history.trim()?;
        assert!(history.status().used_bytes > 0);
        Ok(())
    }

    #[test]
    fn pages_go_back_without_losing_or_repeating_a_line() -> TestResult {
        let dir = tempfile::tempdir()?;
        let history = History::with_cap(dir.path(), 1 << 30)?;
        // Groups of 3 lines of one time.
        let start = Utc::now() - chrono::Duration::hours(1);
        let line = |n: i64| {
            let at = start + chrono::Duration::seconds(n / 3);
            format!("{} stdout F line {n}\n", at.to_rfc3339())
        };
        let text: String = (0..30).map(line).collect();
        write(&history, "ins_1", &text)?;
        history.collect(None)?;
        let (mut seen, mut to) = (Vec::new(), None);
        loop {
            let page = history.page(&query("line", false, 7, to))?;
            seen.extend(page.lines.iter().rev().map(|l| l.text.clone()));
            to = page.until;
            if to.is_none() {
                break;
            }
        }
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), 30);
        Ok(())
    }

    #[test]
    fn a_full_file_starts_again_and_is_read_from_its_start() -> TestResult {
        let dir = tempfile::tempdir()?;
        let history = History::with_cap(dir.path(), 1 << 30)?;
        let path = write(
            &history,
            "ins_1",
            &format!("{} stdout F one, a long one\n", ago(3)),
        )?;
        history.collect(None)?;
        let next = path.with_extension("tmp");
        std::fs::write(&next, format!("{} stdout F two\n", ago(2)))?;
        std::fs::rename(&next, &path)?;
        history.collect(None)?;
        let page = history.page(&query("", false, 10, None))?;
        assert_eq!(texts(&page), ["one, a long one", "two"]);
        Ok(())
    }

    /// As Podman's `conmon` writes a line over 8 KB with another stream's line in the middle of it.
    #[test]
    fn parts_of_a_long_line_meet_across_the_other_stream() {
        let row = |stream: &str, tag: &str, text: &str| {
            format!("2026-12-26T16:05:53.427476931+00:00 {stream} {tag} {text}\n")
        };
        let begun = row("stdout", "P", "long ") + &row("stderr", "F", "ERROR last");
        // The error waits with it, so neither is read twice.
        assert_eq!(parse(begun.as_bytes(), "ins_1").1, 0);
        let text = begun + &row("stdout", "F", "line");
        let (lines, used) = parse(text.as_bytes(), "ins_1");
        let said: Vec<&str> = lines.iter().map(|l| l.message.as_str()).collect();
        assert_eq!((said, used), (vec!["ERROR last", "long line"], text.len()));
    }

    #[test]
    fn levels_are_read_as_the_panel_reads_them() {
        assert_eq!(level_of(r#"{"level":"WARNING","message":"x"}"#), "warn");
        assert_eq!(level_of("2026 ERROR: x"), "error");
        assert_eq!(level_of("no errors here"), "info");
        assert_eq!(level_of("MY_ERROR x"), "info");
    }
}
