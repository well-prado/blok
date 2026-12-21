//! The tantivy index of one team's day: schema, the writer the indexer uses, and the commit
//! payload that makes re-indexing after a crash skip what is already in.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use serde::{Deserialize, Serialize};
use tantivy::schema::{
    FAST, Field, INDEXED, IndexRecordOption, STORED, STRING, Schema, TextFieldIndexing, TextOptions,
};
use tantivy::{Index, IndexReader, IndexWriter, ReloadPolicy, TantivyDocument};

use crate::Error;
use crate::line::LogLine;
use crate::raw::{Record, sync_dir};

/// The schema's fields.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Fields {
    pub time: Field,
    pub seq: Field,
    pub level: Field,
    pub app: Field,
    pub environment: Field,
    pub replica: Field,
    pub source: Field,
    pub trace_id: Field,
    pub span_id: Field,
    pub run_id: Field,
    pub label: Field,
    pub message: Field,
    pub doc: Field,
}

/// The field names a query may name (`level:error`); `time`, `seq` and `doc` are not among them.
pub const QUERY_FIELDS: [&str; 10] = [
    "level",
    "app",
    "environment",
    "replica",
    "source",
    "trace_id",
    "span_id",
    "run_id",
    "label",
    "message",
];

pub(crate) fn schema() -> (Schema, Fields) {
    let mut b = Schema::builder();
    let message = TextOptions::default().set_indexing_options(
        TextFieldIndexing::default()
            .set_tokenizer("default")
            .set_index_option(IndexRecordOption::WithFreqsAndPositions),
    );
    let fields = Fields {
        time: b.add_i64_field("time", INDEXED | FAST),
        seq: b.add_u64_field("seq", INDEXED | FAST),
        level: b.add_text_field("level", STRING),
        app: b.add_text_field("app", STRING),
        environment: b.add_text_field("environment", STRING),
        replica: b.add_text_field("replica", STRING),
        source: b.add_text_field("source", STRING),
        trace_id: b.add_text_field("trace_id", STRING),
        span_id: b.add_text_field("span_id", STRING),
        run_id: b.add_text_field("run_id", STRING),
        label: b.add_text_field("label", STRING),
        message: b.add_text_field("message", message),
        doc: b.add_text_field("doc", STORED),
    };
    (b.build(), fields)
}

/// What a day index's last commit holds, kept as its commit payload.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DayMeta {
    /// The highest ingest sequence number committed: re-indexing skips up to it.
    pub max_seq: u64,
    /// The earliest and latest line times in the index (ns), so a search skips days out of range.
    pub min_ns: i64,
    pub max_ns: i64,
    pub lines: u64,
}

impl DayMeta {
    fn add(&mut self, seq: u64, time_ns: i64) {
        if self.lines == 0 {
            self.min_ns = time_ns;
            self.max_ns = time_ns;
        } else {
            self.min_ns = self.min_ns.min(time_ns);
            self.max_ns = self.max_ns.max(time_ns);
        }
        self.max_seq = self.max_seq.max(seq);
        self.lines += 1;
    }
}

/// One day's index of one team, open for search.
pub(crate) struct DayIndex {
    pub day: String,
    pub path: PathBuf,
    pub index: Index,
    pub reader: IndexReader,
    pub meta: RwLock<DayMeta>,
}

impl std::fmt::Debug for DayIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DayIndex")
            .field("day", &self.day)
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl DayIndex {
    /// Opens a day's index, creating it (in a temporary directory renamed into place) when new.
    pub fn open(days_dir: &Path, day: &str, create: bool) -> Result<Self, Error> {
        let path = days_dir.join(day);
        if !path.exists() {
            if !create {
                return Err(Error::Corrupt(format!("no index for {day}")));
            }
            let tmp = days_dir.join(format!(".tmp-{day}"));
            if tmp.exists() {
                fs::remove_dir_all(&tmp)?;
            }
            fs::create_dir_all(&tmp)?;
            Index::create_in_dir(&tmp, schema().0)?;
            fs::rename(&tmp, &path)?;
            sync_dir(days_dir)?;
        }
        let index = Index::open_in_dir(&path)?;
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()?;
        let meta = index
            .load_metas()?
            .payload
            .and_then(|p| serde_json::from_str(&p).ok())
            .unwrap_or_default();
        Ok(DayIndex {
            day: day.to_owned(),
            path,
            index,
            reader,
            meta: RwLock::new(meta),
        })
    }

    pub fn meta(&self) -> DayMeta {
        self.meta.read().map(|m| *m).unwrap_or_default()
    }
}

/// The writer of the day index the indexer is filling.
pub(crate) struct DayWriter {
    pub day: String,
    writer: IndexWriter,
    fields: Fields,
    committed: DayMeta,
    pending: DayMeta,
    added: u64,
}

impl std::fmt::Debug for DayWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DayWriter")
            .field("day", &self.day)
            .field("added", &self.added)
            .finish_non_exhaustive()
    }
}

impl DayWriter {
    pub fn new(day: &DayIndex, heap_bytes: usize) -> Result<Self, Error> {
        let writer = day
            .index
            .writer_with_num_threads(1, heap_bytes.max(15_000_000))?;
        let committed = day.meta();
        Ok(DayWriter {
            day: day.day.clone(),
            writer,
            fields: schema().1,
            committed,
            pending: committed,
            added: 0,
        })
    }

    /// Adds a record unless its sequence number is already committed; returns whether it was added.
    pub fn add(&mut self, record: &Record) -> Result<bool, Error> {
        if self.committed.lines > 0 && record.seq <= self.committed.max_seq {
            return Ok(false);
        }
        self.writer.add_document(document(&self.fields, record)?)?;
        self.pending.add(record.seq, record.line.time_ns);
        self.added += 1;
        Ok(true)
    }

    /// Commits what was added, with the new [`DayMeta`] as payload, and reloads the day's reader.
    pub fn commit(&mut self, day: &DayIndex) -> Result<(), Error> {
        if self.added == 0 {
            return Ok(());
        }
        let payload =
            serde_json::to_string(&self.pending).map_err(|e| Error::Corrupt(e.to_string()))?;
        let mut prepared = self.writer.prepare_commit()?;
        prepared.set_payload(&payload);
        prepared.commit()?;
        day.reader.reload()?;
        if let Ok(mut meta) = day.meta.write() {
            *meta = self.pending;
        }
        self.committed = self.pending;
        self.added = 0;
        Ok(())
    }
}

fn document(f: &Fields, record: &Record) -> Result<TantivyDocument, Error> {
    let line = &record.line;
    let mut doc = TantivyDocument::default();
    doc.add_i64(f.time, line.time_ns);
    doc.add_u64(f.seq, record.seq);
    for (field, value) in [
        (f.level, &line.level),
        (f.app, &line.app),
        (f.environment, &line.environment),
        (f.replica, &line.replica),
        (f.source, &line.source),
        (f.trace_id, &line.trace_id),
        (f.span_id, &line.span_id),
        (f.run_id, &line.run_id),
    ] {
        if !value.is_empty() {
            doc.add_text(field, value);
        }
    }
    for (key, value) in &line.labels {
        doc.add_text(f.label, format!("{key}={value}"));
    }
    doc.add_text(f.message, &line.message);
    let stored = HitRef {
        seq: record.seq,
        line,
    };
    let json = serde_json::to_string(&stored).map_err(|e| Error::Corrupt(e.to_string()))?;
    doc.add_text(f.doc, json);
    Ok(doc)
}

/// The stored form of a line: a [`crate::Hit`], written without cloning the line.
#[derive(Serialize)]
struct HitRef<'a> {
    seq: u64,
    line: &'a LogLine,
}
