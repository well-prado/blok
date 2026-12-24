//! [`LogStore`]: teams, ingest, the indexer, search and limits.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant};

use blok_otlp::{Encoding, Signal};
use serde::{Deserialize, Serialize};

use crate::Error;
use crate::count::{Count, Counted};
use crate::index::{DayIndex, DayMeta, DayWriter};
use crate::limits::{LimitEvent, LimitKind, Limits};
use crate::line::{Hit, LogLine};
use crate::raw::{self, Cursor, RawLog, Record};
use crate::search::{self, Query};

/// The current time in ns since the Unix epoch. Tests set it; [`Config::new`] reads the system clock.
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

const DAY_NS: i64 = 86_400_000_000_000;

/// Where and how the store keeps its files.
#[derive(Clone)]
pub struct Config {
    /// One directory per team under it.
    pub root: PathBuf,
    /// Limits of a team with none set by [`LogStore::set_limits`].
    pub default_limits: Limits,
    /// A raw segment past this size is closed and a new one started.
    pub segment_bytes: u64,
    /// Memory of a day index's writer (tantivy's indexing arena; at least 15 MB).
    pub writer_heap_bytes: usize,
    /// Raw bytes the indexer reads per commit.
    pub index_batch_bytes: u64,
    pub clock: Clock,
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("root", &self.root)
            .field("default_limits", &self.default_limits)
            .field("segment_bytes", &self.segment_bytes)
            .field("writer_heap_bytes", &self.writer_heap_bytes)
            .field("index_batch_bytes", &self.index_batch_bytes)
            .finish_non_exhaustive()
    }
}

impl Config {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Config {
            root: root.into(),
            default_limits: Limits::default(),
            segment_bytes: 64 * 1024 * 1024,
            writer_heap_bytes: 32 * 1024 * 1024,
            index_batch_bytes: 16 * 1024 * 1024,
            clock: Arc::new(system_now_ns),
        }
    }
}

fn system_now_ns() -> i64 {
    chrono::Utc::now().timestamp_nanos_opt().unwrap_or(i64::MAX)
}

/// The UTC day (`YYYY-MM-DD`) of a time in ns.
pub(crate) fn day_of(ns: i64) -> String {
    chrono::DateTime::from_timestamp_nanos(ns)
        .format("%Y-%m-%d")
        .to_string()
}

/// The body formats [`LogStore::ingest_body`] reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    /// `application/x-ndjson`: BLOK stderr lines, the `http` drain's lines, or plain text lines.
    Ndjson,
    /// OTLP/HTTP `application/json` logs.
    OtlpJson,
    /// OTLP/HTTP `application/x-protobuf` logs.
    OtlpProtobuf,
}

/// An acknowledged batch: its lines are durable and got `first_seq ..= first_seq + lines - 1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestReceipt {
    pub first_seq: u64,
    pub lines: u64,
}

/// What one [`LogStore::index_pending`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexReport {
    pub indexed: u64,
    /// Lines read again after a crash and skipped because their day index already had them.
    pub duplicates: u64,
}

/// One day index of a team.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DayInfo {
    pub day: String,
    pub meta: DayMeta,
    pub bytes: u64,
    /// Every day but today's is closed: read-only once its raw lines are indexed.
    pub closed: bool,
}

#[derive(Debug)]
struct Indexer {
    cursor: Cursor,
    writer: Option<DayWriter>,
}

#[derive(Debug)]
struct Team {
    name: String,
    dir: PathBuf,
    raw: Mutex<RawLog>,
    indexer: Mutex<Indexer>,
    days: RwLock<BTreeMap<String, Arc<DayIndex>>>,
    over_cap: AtomicBool,
}

fn lock<T>(mutex: &Mutex<T>) -> Result<MutexGuard<'_, T>, Error> {
    mutex
        .lock()
        .map_err(|_| Error::Corrupt("a lock was poisoned".into()))
}

impl Team {
    fn open(name: &str, dir: PathBuf, config: &Config) -> Result<Self, Error> {
        let days_dir = dir.join("days");
        fs::create_dir_all(&days_dir)?;
        let cursor = raw::load_cursor(&dir.join("cursor.json"))?;
        let raw = RawLog::open(&dir.join("raw"), config.segment_bytes, cursor)?;
        let mut days = BTreeMap::new();
        for entry in fs::read_dir(&days_dir)? {
            let entry = entry?;
            let day = entry.file_name().to_string_lossy().into_owned();
            if day.starts_with(".tmp-") {
                fs::remove_dir_all(entry.path())?;
            } else if entry.file_type()?.is_dir() {
                days.insert(
                    day.clone(),
                    Arc::new(DayIndex::open(&days_dir, &day, false)?),
                );
            }
        }
        Ok(Team {
            name: name.to_owned(),
            dir,
            raw: Mutex::new(raw),
            indexer: Mutex::new(Indexer {
                cursor,
                writer: None,
            }),
            days: RwLock::new(days),
            over_cap: AtomicBool::new(false),
        })
    }

    fn day_index(&self, day: &str) -> Result<Arc<DayIndex>, Error> {
        let mut days = self
            .days
            .write()
            .map_err(|_| Error::Corrupt("days lock".into()))?;
        if let Some(found) = days.get(day) {
            return Ok(found.clone());
        }
        let opened = Arc::new(DayIndex::open(&self.dir.join("days"), day, true)?);
        days.insert(day.to_owned(), opened.clone());
        Ok(opened)
    }

    fn day_list(&self) -> Result<Vec<Arc<DayIndex>>, Error> {
        let days = self
            .days
            .read()
            .map_err(|_| Error::Corrupt("days lock".into()))?;
        Ok(days.values().cloned().collect())
    }
}

/// A team name: 1 to 64 of `A-Z a-z 0-9 _ - .`, not starting with a dot. It names a directory.
fn check_team(name: &str) -> Result<(), Error> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
    if ok {
        Ok(())
    } else {
        Err(Error::InvalidTeam(name.to_owned()))
    }
}

fn dir_size(path: &Path) -> Result<u64, Error> {
    let mut total = 0;
    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e.into()),
    };
    for entry in entries {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            total += dir_size(&entry.path())?;
        } else if kind.is_file() {
            total += entry.metadata()?.len();
        }
    }
    Ok(total)
}

fn otlp(encoding: Encoding, body: &[u8], now: i64) -> Result<Vec<LogLine>, Error> {
    let request = blok_otlp::decode(Signal::Logs, encoding, body)
        .map_err(|e| Error::InvalidBody(e.to_string()))?;
    Ok(crate::parse::parse_otlp(&request, now))
}

/// The log store: one directory per team under [`Config::root`].
#[derive(Debug)]
pub struct LogStore {
    config: Config,
    teams: Mutex<HashMap<String, Arc<Team>>>,
    limits: RwLock<HashMap<String, Limits>>,
}

impl LogStore {
    pub fn open(config: Config) -> Result<Self, Error> {
        fs::create_dir_all(&config.root)?;
        Ok(LogStore {
            config,
            teams: Mutex::new(HashMap::new()),
            limits: RwLock::new(HashMap::new()),
        })
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    fn now(&self) -> i64 {
        (self.config.clock)()
    }

    fn team(&self, name: &str) -> Result<Arc<Team>, Error> {
        check_team(name)?;
        let mut teams = lock(&self.teams)?;
        if let Some(team) = teams.get(name) {
            return Ok(team.clone());
        }
        let team = Arc::new(Team::open(name, self.config.root.join(name), &self.config)?);
        teams.insert(name.to_owned(), team.clone());
        Ok(team)
    }

    /// The team if it has a directory; reads never create one.
    fn existing_team(&self, name: &str) -> Result<Option<Arc<Team>>, Error> {
        check_team(name)?;
        if self.config.root.join(name).is_dir() {
            self.team(name).map(Some)
        } else {
            Ok(None)
        }
    }

    /// The teams with a directory under the root.
    pub fn team_names(&self) -> Result<Vec<String>, Error> {
        let mut names = Vec::new();
        for entry in fs::read_dir(&self.config.root)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type()?.is_dir() && check_team(&name).is_ok() {
                names.push(name);
            }
        }
        names.sort();
        Ok(names)
    }

    /// Appends the lines to the team's raw log and `fsync`s them. On `Ok` they are durable and
    /// will be searchable after the next [`LogStore::index_pending`], exactly once.
    pub fn ingest(&self, team: &str, lines: &[LogLine]) -> Result<IngestReceipt, Error> {
        let handle = self.team(team)?;
        if handle.over_cap.load(Ordering::Acquire) {
            let limits = self.limits(team);
            return Err(Error::OverDiskCap {
                team: team.to_owned(),
                used: dir_size(&handle.dir)?,
                cap: limits.disk_cap_bytes,
            });
        }
        self.append(&handle, lines)
    }

    fn append(&self, team: &Team, lines: &[LogLine]) -> Result<IngestReceipt, Error> {
        let mut raw = lock(&team.raw)?;
        if lines.is_empty() {
            return Ok(IngestReceipt {
                first_seq: raw.next_seq(),
                lines: 0,
            });
        }
        let (first, _) = raw.append(lines, self.now())?;
        Ok(IngestReceipt {
            first_seq: first,
            lines: lines.len() as u64,
        })
    }

    /// Parses a request body and ingests its lines.
    pub fn ingest_body(
        &self,
        team: &str,
        format: Format,
        body: &[u8],
    ) -> Result<IngestReceipt, Error> {
        let now = self.now();
        let lines = match format {
            Format::Ndjson => crate::parse::parse_ndjson(body, now)?,
            Format::OtlpJson => otlp(Encoding::Json, body, now)?,
            Format::OtlpProtobuf => otlp(Encoding::Protobuf, body, now)?,
        };
        self.ingest(team, &lines)
    }

    /// Indexes what the team's raw log holds past the committed cursor, then commits the cursor
    /// and deletes the raw segments it moved past.
    pub fn index_pending(&self, team: &str) -> Result<IndexReport, Error> {
        let Some(team) = self.existing_team(team)? else {
            return Ok(IndexReport::default());
        };
        let mut indexer = lock(&team.indexer)?;
        let raw_dir = team.dir.join("raw");
        let mut report = IndexReport::default();
        loop {
            let synced = lock(&team.raw)?.synced();
            let (records, next) = raw::read_pending(
                &raw_dir,
                indexer.cursor,
                synced,
                self.config.index_batch_bytes,
            )?;
            if records.is_empty() && next == indexer.cursor {
                break;
            }
            self.index_records(&team, &mut indexer, &records, &mut report)?;
            raw::store_cursor(&team.dir.join("cursor.json"), next)?;
            indexer.cursor = next;
            raw::drop_indexed_segments(&raw_dir, next)?;
        }
        Ok(report)
    }

    fn index_records(
        &self,
        team: &Team,
        indexer: &mut Indexer,
        records: &[Record],
        report: &mut IndexReport,
    ) -> Result<(), Error> {
        let mut writers: BTreeMap<String, DayWriter> = BTreeMap::new();
        if let Some(writer) = indexer.writer.take() {
            writers.insert(writer.day.clone(), writer);
        }
        for record in records {
            let day = day_of(record.at);
            if !writers.contains_key(&day) {
                let index = team.day_index(&day)?;
                writers.insert(
                    day.clone(),
                    DayWriter::new(&index, self.config.writer_heap_bytes)?,
                );
            }
            let Some(writer) = writers.get_mut(&day) else {
                continue;
            };
            if writer.add(record)? {
                report.indexed += 1;
            } else {
                report.duplicates += 1;
            }
        }
        for (day, writer) in &mut writers {
            writer.commit(team.day_index(day)?.as_ref())?;
        }
        // Keep the newest day's writer open; the older ones are closed (read-only) by dropping.
        indexer.writer = writers.pop_last().map(|(_, w)| w);
        Ok(())
    }

    /// Indexes every team's pending lines; a team that fails is logged and skipped.
    pub fn index_all_pending(&self) -> Result<IndexReport, Error> {
        let mut total = IndexReport::default();
        for name in self.team_names()? {
            match self.index_pending(&name) {
                Ok(r) => {
                    total.indexed += r.indexed;
                    total.duplicates += r.duplicates;
                }
                Err(e) => tracing::error!(team = %name, error = %e, "blok-logs: indexing failed"),
            }
        }
        Ok(total)
    }

    /// Searches one team's indexed lines, newest first. The team comes from the caller (the
    /// server's authenticated team), never from the query: each team has its own indexes.
    pub fn search(&self, team: &str, query: &Query) -> Result<Vec<Hit>, Error> {
        let built = search::build(query)?;
        let Some(team) = self.existing_team(team)? else {
            return Ok(Vec::new());
        };
        search::run(&team.day_list()?, query, built.as_ref())
    }

    /// Counts one team's indexed lines, or sums a number in them, by a field or label and by
    /// time step. Like [`LogStore::search`], it never names a team in the query.
    pub fn count(&self, team: &str, count: &Count) -> Result<Counted, Error> {
        match self.existing_team(team)? {
            Some(team) => crate::count::run(&team.day_list()?, count),
            None => Ok(Counted::default()),
        }
    }

    /// The team's day indexes, oldest first.
    pub fn days(&self, team: &str) -> Result<Vec<DayInfo>, Error> {
        let Some(team) = self.existing_team(team)? else {
            return Ok(Vec::new());
        };
        let today = day_of(self.now());
        team.day_list()?
            .iter()
            .map(|d| {
                Ok(DayInfo {
                    day: d.day.clone(),
                    meta: d.meta(),
                    bytes: dir_size(&d.path)?,
                    closed: d.day != today,
                })
            })
            .collect()
    }

    /// Bytes the team holds on disk (raw log and indexes).
    pub fn disk_usage(&self, team: &str) -> Result<u64, Error> {
        check_team(team)?;
        dir_size(&self.config.root.join(team))
    }

    pub fn set_limits(&self, team: &str, limits: Limits) -> Result<(), Error> {
        check_team(team)?;
        let mut all = self
            .limits
            .write()
            .map_err(|_| Error::Corrupt("limits lock".into()))?;
        all.insert(team.to_owned(), limits);
        Ok(())
    }

    pub fn limits(&self, team: &str) -> Limits {
        self.limits
            .read()
            .ok()
            .and_then(|all| all.get(team).copied())
            .unwrap_or(self.config.default_limits)
    }

    /// Applies the team's retention, then its disk cap (oldest closed day first). Returns what it
    /// deleted; each event is also logged and ingested into the team's own logs.
    pub fn enforce_limits(&self, team: &str) -> Result<Vec<LimitEvent>, Error> {
        let Some(handle) = self.existing_team(team)? else {
            return Ok(Vec::new());
        };
        let now = self.now();
        let today = day_of(now);
        let limits = self.limits(team);
        let cutoff =
            day_of(now.saturating_sub(i64::from(limits.retention_days).saturating_mul(DAY_NS)));
        let mut events = Vec::new();
        for day in handle.day_list()? {
            if day.day < cutoff && day.day != today {
                let bytes = self.delete_day(&handle, &day.day)?;
                events.push(self.event(team, LimitKind::Retention, &day.day, bytes, now));
            }
        }
        self.enforce_cap(&handle, &limits, &today, now, &mut events)?;
        for event in &events {
            self.record_event(&handle, event);
        }
        Ok(events)
    }

    fn enforce_cap(
        &self,
        team: &Team,
        limits: &Limits,
        today: &str,
        now: i64,
        events: &mut Vec<LimitEvent>,
    ) -> Result<(), Error> {
        loop {
            let used = dir_size(&team.dir)?;
            if used <= limits.disk_cap_bytes {
                team.over_cap.store(false, Ordering::Release);
                return Ok(());
            }
            let oldest = team.day_list()?.into_iter().find(|d| d.day != today);
            if let Some(day) = oldest {
                let bytes = self.delete_day(team, &day.day)?;
                events.push(self.event(&team.name, LimitKind::DiskCap, &day.day, bytes, now));
            } else {
                if !team.over_cap.swap(true, Ordering::AcqRel) {
                    events.push(self.event(&team.name, LimitKind::OverCap, "", used, now));
                }
                return Ok(());
            }
        }
    }

    fn event(&self, team: &str, kind: LimitKind, day: &str, bytes: u64, at_ns: i64) -> LimitEvent {
        let _ = self;
        LimitEvent {
            team: team.to_owned(),
            kind,
            day: day.to_owned(),
            bytes,
            at_ns,
        }
    }

    fn record_event(&self, team: &Team, event: &LimitEvent) {
        let message = event.message();
        tracing::warn!(team = %event.team, kind = ?event.kind, day = %event.day, bytes = event.bytes, "blok-logs: {message}");
        let mut line = LogLine {
            time_ns: event.at_ns,
            level: "warn".into(),
            message,
            app: "blok-logs".into(),
            source: "blok-logs".into(),
            ..LogLine::default()
        };
        line.add_label("event", event.kind.as_str());
        if !event.day.is_empty() {
            line.add_label("day", &event.day);
        }
        line.add_label("bytes", &event.bytes.to_string());
        if let Err(e) = self.append(team, &[line]) {
            tracing::error!(team = %event.team, error = %e, "blok-logs: could not record a limit event");
        }
    }

    /// Deletes a day's index (closing its writer first); returns the bytes it held.
    fn delete_day(&self, team: &Team, day: &str) -> Result<u64, Error> {
        let _ = self;
        let mut indexer = lock(&team.indexer)?;
        if indexer.writer.as_ref().is_some_and(|w| w.day == day) {
            indexer.writer = None;
        }
        let removed = team
            .days
            .write()
            .map_err(|_| Error::Corrupt("days lock".into()))?
            .remove(day);
        let path = team.dir.join("days").join(day);
        let bytes = dir_size(&path)?;
        drop(removed);
        if path.exists() {
            fs::remove_dir_all(&path)?;
        }
        Ok(bytes)
    }
}

/// Runs the indexer on its own thread: every `every`, indexes each team's pending lines, and
/// once a minute enforces each team's limits; stops when `stop` is set.
pub fn spawn_indexer(
    store: Arc<LogStore>,
    every: Duration,
    stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut last_limits: Option<Instant> = None;
        while !stop.load(Ordering::Acquire) {
            if let Err(e) = store.index_all_pending() {
                tracing::error!(error = %e, "blok-logs: indexer pass failed");
            }
            if last_limits.is_none_or(|t| t.elapsed() >= Duration::from_mins(1)) {
                for team in store.team_names().unwrap_or_default() {
                    if let Err(e) = store.enforce_limits(&team) {
                        tracing::error!(team = %team, error = %e, "blok-logs: enforcing limits failed");
                    }
                }
                last_limits = Some(Instant::now());
            }
            std::thread::sleep(every);
        }
        let _ = store.index_all_pending();
    })
}
