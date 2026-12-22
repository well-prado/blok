//! `blok_objects::ObjectIndex` over a database of its own (CLOUD-18): buckets, objects, uploads,
//! blobs with their placement and access keys, on `SQLite` or Postgres.
//!
//! The tables are not the project's host schema: they have their own migration scope and are only
//! made in the database `blokctl objects` is given.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use blok_domain::BlokError;
use blok_objects::index::{Change, From, ObjectIndex, Outcome};
use blok_objects::model::{BlobRecord, Bucket, Credential, Object, Part, Segment, Upload};
use sqlx::any::AnyRow;
use sqlx::{Any, Connection, Row, Transaction};

use crate::schema::MIGRATIONS_TABLE;
use crate::store::{Conn, SqlStore, map_json_err, map_sql_err};

const SCOPE: &str = "objects";
const SQLITE_READERS: usize = 4;

/// `{key}` is a text column compared byte by byte, which is the order S3 lists keys in: Postgres
/// would use the database's collation, `SQLite` already compares bytes.
const MIGRATIONS: &[&[&str]] = &[&[
    "CREATE TABLE blok_object_buckets (
        name TEXT PRIMARY KEY,
        created_ms BIGINT NOT NULL
    )",
    // An object of one blob names it in `blob`; one of several has them in `blok_object_parts`
    // under `parts_of`; an empty one has neither.
    "CREATE TABLE blok_object_keys (
        bucket TEXT NOT NULL,
        object_key {key} NOT NULL,
        size BIGINT NOT NULL,
        etag TEXT NOT NULL,
        headers_json TEXT NOT NULL,
        modified_ms BIGINT NOT NULL,
        blob TEXT,
        parts_of TEXT,
        PRIMARY KEY (bucket, object_key)
    )",
    "CREATE INDEX blok_object_keys_blob ON blok_object_keys (blob)",
    "CREATE TABLE blok_object_uploads (
        id TEXT PRIMARY KEY,
        bucket TEXT NOT NULL,
        object_key TEXT NOT NULL,
        headers_json TEXT NOT NULL,
        started_ms BIGINT NOT NULL
    )",
    "CREATE INDEX blok_object_uploads_age ON blok_object_uploads (started_ms)",
    "CREATE INDEX blok_object_uploads_bucket ON blok_object_uploads (bucket)",
    // Parts of an open upload, and of the object it became.
    "CREATE TABLE blok_object_parts (
        parts_of TEXT NOT NULL,
        number BIGINT NOT NULL,
        blob TEXT,
        size BIGINT NOT NULL,
        etag TEXT NOT NULL,
        modified_ms BIGINT NOT NULL,
        PRIMARY KEY (parts_of, number)
    )",
    "CREATE INDEX blok_object_parts_blob ON blok_object_parts (blob)",
    "CREATE TABLE blok_object_blobs (
        blob {key} PRIMARY KEY,
        size BIGINT NOT NULL,
        placement_json TEXT NOT NULL,
        touched_ms BIGINT NOT NULL,
        repair_ms BIGINT
    )",
    "CREATE INDEX blok_object_blobs_repair ON blok_object_blobs (repair_ms)
        WHERE repair_ms IS NOT NULL",
    "CREATE INDEX blok_object_blobs_age ON blok_object_blobs (touched_ms)",
    "CREATE TABLE blok_object_credentials (
        access_key TEXT PRIMARY KEY,
        label TEXT NOT NULL,
        buckets_json TEXT,
        read_only BIGINT NOT NULL,
        created_ms BIGINT NOT NULL
    )",
]];

type Tx<'c> = Transaction<'c, Any>;
type Result<T> = std::result::Result<T, BlokError>;

/// The object store's index.
#[derive(Debug, Clone)]
pub struct SqlObjects {
    store: SqlStore,
    writers: usize,
    /// `SQLite` file: connections that only read. In WAL mode they never wait for the one that
    /// writes, which holds its own through the disk sync of every commit.
    readers: Arc<Vec<SqlStore>>,
    turn: Arc<AtomicUsize>,
}

fn err(op: &'static str) -> impl Fn(sqlx::Error) -> BlokError {
    move |e| map_sql_err(op, &e)
}

fn json<T: serde::Serialize>(value: &T) -> Result<String> {
    serde_json::to_string(value).map_err(|e| map_json_err("objects.json", &e))
}

fn from_json<T: serde::de::DeserializeOwned>(raw: &str) -> Result<T> {
    serde_json::from_str(raw).map_err(|e| map_json_err("objects.json", &e))
}

fn get<'r, T>(row: &'r AnyRow, name: &str) -> Result<T>
where
    T: sqlx::Decode<'r, Any> + sqlx::Type<Any>,
{
    row.try_get(name).map_err(err("objects.row"))
}

fn unsigned(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

fn signed(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

impl SqlObjects {
    /// Opens the index at `sqlite://..` or `postgres://..` and makes its tables. A `SQLite` file
    /// is synced on every commit: an acknowledged object outlives a power loss.
    pub async fn connect(database_url: &str, max_connections: u32) -> Result<Self> {
        let store = SqlStore::connect_plain(database_url, max_connections).await?;
        if !store.is_postgres {
            sqlx::query("PRAGMA synchronous = FULL")
                .execute(&mut *store.conn().await?)
                .await
                .map_err(err("objects.pragma"))?;
        }
        let writers = if store.is_postgres {
            usize::try_from(max_connections / 2)
                .unwrap_or(1)
                .clamp(1, 8)
        } else {
            1
        };
        let mut this = Self {
            store,
            writers,
            readers: Arc::default(),
            turn: Arc::default(),
        };
        this.migrate().await?;
        // Every connection to `:memory:` is a database of its own.
        if !this.store.is_postgres && !database_url.contains(":memory:") {
            let mut readers = Vec::new();
            for _ in 0..SQLITE_READERS {
                readers.push(SqlStore::connect_plain(database_url, 1).await?);
            }
            this.readers = Arc::new(readers);
        }
        Ok(this)
    }

    /// A connection for one read.
    async fn reader(&self) -> Result<Conn<'_>> {
        if self.readers.is_empty() {
            return self.store.conn().await;
        }
        let turn = self.turn.fetch_add(1, Ordering::Relaxed);
        self.readers[turn % self.readers.len()].conn().await
    }

    async fn migrate(&self) -> Result<()> {
        let mut conn = self.store.conn().await?;
        let mut tx = self.store.begin_schema_tx(&mut conn).await?;
        sqlx::query(MIGRATIONS_TABLE)
            .execute(&mut *tx)
            .await
            .map_err(err("objects.migrate"))?;
        let done: Vec<i64> =
            sqlx::query_scalar("SELECT version FROM blok_schema_migrations WHERE scope = $1")
                .bind(SCOPE)
                .fetch_all(&mut *tx)
                .await
                .map_err(err("objects.migrate"))?;
        let key = if self.store.is_postgres {
            "TEXT COLLATE \"C\""
        } else {
            "TEXT"
        };
        for (version, statements) in (1_i64..).zip(MIGRATIONS) {
            if done.contains(&version) {
                continue;
            }
            for statement in *statements {
                sqlx::query(sqlx::AssertSqlSafe(statement.replace("{key}", key)))
                    .execute(&mut *tx)
                    .await
                    .map_err(err("objects.migrate"))?;
            }
            sqlx::query(
                "INSERT INTO blok_schema_migrations (scope, version, name, applied_at_ms)
                 VALUES ($1, $2, $3, $4)",
            )
            .bind(SCOPE)
            .bind(version)
            .bind(format!("objects_{version}"))
            .bind(blok_objects::now_ms())
            .execute(&mut *tx)
            .await
            .map_err(err("objects.migrate"))?;
        }
        tx.commit().await.map_err(err("objects.migrate"))
    }

    async fn apply_one(&self, tx: &mut Tx<'_>, change: &Change) -> Result<Outcome> {
        match change {
            Change::CreateBucket(bucket) => create_bucket(tx, bucket).await,
            Change::DeleteBucket(name) => self.delete_bucket(tx, name).await,
            Change::PutObject {
                object,
                blob,
                only_if_absent,
            } => {
                let gone = self.touch_blobs(tx, object, blob.as_ref()).await?;
                if gone {
                    return Ok(Outcome::BlobGone);
                }
                self.put_object(tx, object, None, *only_if_absent).await
            }
            Change::DeleteObject { bucket, key } => {
                if !self.lock_bucket(tx, bucket).await? {
                    return Ok(Outcome::NoBucket);
                }
                delete_object(tx, bucket, key).await?;
                Ok(Outcome::Done)
            }
            Change::StartUpload(upload) => self.start_upload(tx, upload).await,
            Change::PutPart { upload, part, blob } => {
                if !self.lock_upload(tx, upload).await? {
                    return Ok(Outcome::NoUpload);
                }
                if let Some(blob) = blob {
                    write_blob(tx, blob).await?;
                }
                write_part(tx, upload, part).await?;
                Ok(Outcome::Done)
            }
            Change::CompleteUpload {
                upload,
                parts,
                object,
                only_if_absent,
            } => {
                self.complete_upload(tx, upload, parts, object, *only_if_absent)
                    .await
            }
            Change::AbortUpload(id) => {
                let found = delete_upload(tx, id).await?;
                if !found {
                    return Ok(Outcome::NoUpload);
                }
                delete_parts(tx, id).await?;
                Ok(Outcome::Done)
            }
        }
    }

    /// Whether the bucket exists, keeping it from being deleted until the transaction ends.
    async fn lock_bucket(&self, tx: &mut Tx<'_>, name: &str) -> Result<bool> {
        let sql = if self.store.is_postgres {
            "SELECT name FROM blok_object_buckets WHERE name = $1 FOR KEY SHARE"
        } else {
            "SELECT name FROM blok_object_buckets WHERE name = $1"
        };
        found(tx, sql, name).await
    }

    /// Whether the upload is open, keeping it so until the transaction ends.
    async fn lock_upload(&self, tx: &mut Tx<'_>, id: &str) -> Result<bool> {
        let sql = if self.store.is_postgres {
            "SELECT id FROM blok_object_uploads WHERE id = $1 FOR UPDATE"
        } else {
            "SELECT id FROM blok_object_uploads WHERE id = $1"
        };
        found(tx, sql, id).await
    }

    async fn delete_bucket(&self, tx: &mut Tx<'_>, name: &str) -> Result<Outcome> {
        let lock = if self.store.is_postgres {
            "SELECT name FROM blok_object_buckets WHERE name = $1 FOR UPDATE"
        } else {
            "SELECT name FROM blok_object_buckets WHERE name = $1"
        };
        if !found(tx, lock, name).await? {
            return Ok(Outcome::NoBucket);
        }
        for used in [
            "SELECT bucket FROM blok_object_keys WHERE bucket = $1 LIMIT 1",
            "SELECT bucket FROM blok_object_uploads WHERE bucket = $1 LIMIT 1",
        ] {
            if found(tx, used, name).await? {
                return Ok(Outcome::BucketNotEmpty);
            }
        }
        sqlx::query("DELETE FROM blok_object_buckets WHERE name = $1")
            .bind(name)
            .execute(&mut **tx)
            .await
            .map_err(err("objects.bucket.delete"))?;
        Ok(Outcome::Done)
    }

    /// Records the blob just written, or marks the ones a copy points at as used now. Says
    /// whether one of those was collected: the collector takes the same rows.
    async fn touch_blobs(
        &self,
        tx: &mut Tx<'_>,
        object: &Object,
        written: Option<&BlobRecord>,
    ) -> Result<bool> {
        if let Some(blob) = written {
            write_blob(tx, blob).await?;
            return Ok(false);
        }
        for segment in &object.segments {
            let touched =
                sqlx::query("UPDATE blok_object_blobs SET touched_ms = $2 WHERE blob = $1")
                    .bind(&segment.blob)
                    .bind(blok_objects::now_ms())
                    .execute(&mut **tx)
                    .await
                    .map_err(err("objects.blob.touch"))?;
            if touched.rows_affected() == 0 {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Writes the object over what its key held. `parts_of`: its parts are already there.
    async fn put_object(
        &self,
        tx: &mut Tx<'_>,
        object: &Object,
        parts_of: Option<&str>,
        only_if_absent: bool,
    ) -> Result<Outcome> {
        if !self.lock_bucket(tx, &object.bucket).await? {
            return Ok(Outcome::NoBucket);
        }
        let (bucket, key) = (&object.bucket, &object.key);
        let replaced = delete_object(tx, bucket, key).await?;
        if replaced && only_if_absent {
            return Ok(Outcome::KeyExists);
        }
        let own = format!("object:{bucket}/{key}");
        let (blob, parts_of) = match (parts_of, object.segments.as_slice()) {
            (Some(upload), _) => (None, Some(upload)),
            (None, []) => (None, None),
            (None, [one]) => (Some(one.blob.as_str()), None),
            (None, several) => {
                for (number, segment) in (1..).zip(several) {
                    let part = Part {
                        number,
                        blob: Some(segment.blob.clone()),
                        size: segment.size,
                        etag: String::new(),
                        modified_ms: object.modified_ms,
                    };
                    write_part(tx, &own, &part).await?;
                }
                (None, Some(own.as_str()))
            }
        };
        let conflict = if only_if_absent {
            "ON CONFLICT (bucket, object_key) DO NOTHING"
        } else {
            "ON CONFLICT (bucket, object_key) DO UPDATE SET
                size = EXCLUDED.size, etag = EXCLUDED.etag, headers_json = EXCLUDED.headers_json,
                modified_ms = EXCLUDED.modified_ms, blob = EXCLUDED.blob, parts_of = EXCLUDED.parts_of"
        };
        let done = sqlx::query(sqlx::AssertSqlSafe(format!(
            "INSERT INTO blok_object_keys
                (bucket, object_key, size, etag, headers_json, modified_ms, blob, parts_of)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8) {conflict}"
        )))
        .bind(bucket)
        .bind(key)
        .bind(signed(object.size))
        .bind(&object.etag)
        .bind(json(&object.headers)?)
        .bind(object.modified_ms)
        .bind(blob)
        .bind(parts_of)
        .execute(&mut **tx)
        .await
        .map_err(err("objects.put"))?;
        Ok(if done.rows_affected() == 0 {
            Outcome::KeyExists
        } else {
            Outcome::Done
        })
    }

    async fn start_upload(&self, tx: &mut Tx<'_>, upload: &Upload) -> Result<Outcome> {
        if !self.lock_bucket(tx, &upload.bucket).await? {
            return Ok(Outcome::NoBucket);
        }
        sqlx::query(
            "INSERT INTO blok_object_uploads (id, bucket, object_key, headers_json, started_ms)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(&upload.id)
        .bind(&upload.bucket)
        .bind(&upload.key)
        .bind(json(&upload.headers)?)
        .bind(upload.started_ms)
        .execute(&mut **tx)
        .await
        .map_err(err("objects.upload.start"))?;
        Ok(Outcome::Done)
    }

    async fn complete_upload(
        &self,
        tx: &mut Tx<'_>,
        id: &str,
        listed: &[(u32, String)],
        object: &Object,
        only_if_absent: bool,
    ) -> Result<Outcome> {
        if !self.lock_upload(tx, id).await? {
            return Ok(Outcome::NoUpload);
        }
        let rows = sqlx::query("SELECT number, etag FROM blok_object_parts WHERE parts_of = $1")
            .bind(id)
            .fetch_all(&mut **tx)
            .await
            .map_err(err("objects.upload.parts"))?;
        let mut uploaded = BTreeMap::new();
        for row in &rows {
            uploaded.insert(get::<i64>(row, "number")?, get::<String>(row, "etag")?);
        }
        for (number, etag) in listed {
            // A part sent again since the caller read them has another ETag.
            if uploaded.remove(&i64::from(*number)).as_ref() != Some(etag) {
                return Ok(Outcome::InvalidPart);
            }
        }
        let outcome = self
            .put_object(tx, object, Some(id), only_if_absent)
            .await?;
        if outcome != Outcome::Done {
            return Ok(outcome);
        }
        // Parts the client left out are not part of the object.
        for number in uploaded.keys() {
            sqlx::query("DELETE FROM blok_object_parts WHERE parts_of = $1 AND number = $2")
                .bind(id)
                .bind(*number)
                .execute(&mut **tx)
                .await
                .map_err(err("objects.upload.drop_part"))?;
        }
        delete_upload(tx, id).await?;
        Ok(Outcome::Done)
    }
}

async fn found(tx: &mut Tx<'_>, sql: &'static str, value: &str) -> Result<bool> {
    sqlx::query(sql)
        .bind(value)
        .fetch_optional(&mut **tx)
        .await
        .map(|row| row.is_some())
        .map_err(err("objects.find"))
}

async fn create_bucket(tx: &mut Tx<'_>, bucket: &Bucket) -> Result<Outcome> {
    let done = sqlx::query(
        "INSERT INTO blok_object_buckets (name, created_ms) VALUES ($1, $2)
         ON CONFLICT (name) DO NOTHING",
    )
    .bind(&bucket.name)
    .bind(bucket.created_ms)
    .execute(&mut **tx)
    .await
    .map_err(err("objects.bucket.create"))?;
    Ok(if done.rows_affected() == 0 {
        Outcome::BucketExists
    } else {
        Outcome::Done
    })
}

/// Deletes the object under a key and its list of parts. Says whether there was one.
async fn delete_object(tx: &mut Tx<'_>, bucket: &str, key: &str) -> Result<bool> {
    let row = sqlx::query(
        "DELETE FROM blok_object_keys WHERE bucket = $1 AND object_key = $2 RETURNING parts_of",
    )
    .bind(bucket)
    .bind(key)
    .fetch_optional(&mut **tx)
    .await
    .map_err(err("objects.delete"))?;
    let Some(row) = row else { return Ok(false) };
    if let Some(parts_of) = get::<Option<String>>(&row, "parts_of")? {
        delete_parts(tx, &parts_of).await?;
    }
    Ok(true)
}

async fn delete_parts(tx: &mut Tx<'_>, parts_of: &str) -> Result<()> {
    sqlx::query("DELETE FROM blok_object_parts WHERE parts_of = $1")
        .bind(parts_of)
        .execute(&mut **tx)
        .await
        .map(drop)
        .map_err(err("objects.parts.delete"))
}

async fn delete_upload(tx: &mut Tx<'_>, id: &str) -> Result<bool> {
    sqlx::query("DELETE FROM blok_object_uploads WHERE id = $1")
        .bind(id)
        .execute(&mut **tx)
        .await
        .map(|done| done.rows_affected() > 0)
        .map_err(err("objects.upload.delete"))
}

async fn write_part(tx: &mut Tx<'_>, parts_of: &str, part: &Part) -> Result<()> {
    sqlx::query(
        "INSERT INTO blok_object_parts (parts_of, number, blob, size, etag, modified_ms)
         VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT (parts_of, number) DO UPDATE SET
            blob = EXCLUDED.blob, size = EXCLUDED.size, etag = EXCLUDED.etag,
            modified_ms = EXCLUDED.modified_ms",
    )
    .bind(parts_of)
    .bind(i64::from(part.number))
    .bind(part.blob.as_deref())
    .bind(signed(part.size))
    .bind(&part.etag)
    .bind(part.modified_ms)
    .execute(&mut **tx)
    .await
    .map(drop)
    .map_err(err("objects.part.put"))
}

/// Records a blob. The same bytes written again keep the copies they had and gain the new ones.
async fn write_blob(tx: &mut Tx<'_>, blob: &BlobRecord) -> Result<()> {
    let now = blok_objects::now_ms();
    let repair = blob.needs_repair.then_some(now);
    let before = sqlx::query("SELECT placement_json FROM blok_object_blobs WHERE blob = $1")
        .bind(&blob.blob)
        .fetch_optional(&mut **tx)
        .await
        .map_err(err("objects.blob.find"))?;
    let mut placement = blob.placement.clone();
    let mut moved = false;
    if let Some(row) = before {
        let old: Vec<String> = from_json(&get::<String>(&row, "placement_json")?)?;
        for name in old {
            if !placement.contains(&name) {
                placement.push(name);
                // More copies than asked for: a repair settles which ones stay recorded.
                moved = true;
            }
        }
    }
    sqlx::query(
        "INSERT INTO blok_object_blobs (blob, size, placement_json, touched_ms, repair_ms)
         VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (blob) DO UPDATE SET
            placement_json = EXCLUDED.placement_json, touched_ms = EXCLUDED.touched_ms,
            repair_ms = COALESCE(EXCLUDED.repair_ms, blok_object_blobs.repair_ms)",
    )
    .bind(&blob.blob)
    .bind(signed(blob.size))
    .bind(json(&placement)?)
    .bind(now)
    .bind(repair.or(moved.then_some(now)))
    .execute(&mut **tx)
    .await
    .map(drop)
    .map_err(err("objects.blob.put"))
}

fn blob_record(row: &AnyRow) -> Result<BlobRecord> {
    Ok(BlobRecord {
        blob: get(row, "blob")?,
        size: unsigned(get(row, "size")?),
        placement: from_json(&get::<String>(row, "placement_json")?)?,
        needs_repair: get::<Option<i64>>(row, "repair_ms")?.is_some(),
    })
}

fn object(row: &AnyRow, bucket: &str) -> Result<Object> {
    let size = unsigned(get(row, "size")?);
    let blob: Option<String> = get(row, "blob")?;
    Ok(Object {
        bucket: bucket.to_owned(),
        key: get(row, "object_key")?,
        size,
        etag: get(row, "etag")?,
        headers: from_json(&get::<String>(row, "headers_json")?)?,
        modified_ms: get(row, "modified_ms")?,
        segments: blob
            .map(|blob| Segment { blob, size })
            .into_iter()
            .collect(),
    })
}

fn part(row: &AnyRow) -> Result<Part> {
    Ok(Part {
        number: u32::try_from(get::<i64>(row, "number")?).unwrap_or(0),
        blob: get(row, "blob")?,
        size: unsigned(get(row, "size")?),
        etag: get(row, "etag")?,
        modified_ms: get(row, "modified_ms")?,
    })
}

fn credential(row: &AnyRow) -> Result<Credential> {
    let buckets: Option<String> = get(row, "buckets_json")?;
    Ok(Credential {
        access_key: get(row, "access_key")?,
        label: get(row, "label")?,
        buckets: buckets.map(|raw| from_json(&raw)).transpose()?,
        read_only: get::<i64>(row, "read_only")? != 0,
        created_ms: get(row, "created_ms")?,
    })
}

fn bucket(row: &AnyRow) -> Result<Bucket> {
    Ok(Bucket {
        name: get(row, "name")?,
        created_ms: get(row, "created_ms")?,
    })
}

#[async_trait]
impl ObjectIndex for SqlObjects {
    async fn apply(&self, changes: &[Change]) -> Result<Vec<Outcome>> {
        let mut conn = self.store.conn().await?;
        let mut tx = if self.store.is_postgres {
            conn.begin().await
        } else {
            // The write lock up front: another `blokctl objects` on the file waits its turn.
            conn.begin_with("BEGIN IMMEDIATE").await
        }
        .map_err(err("objects.begin"))?;
        let mut outcomes = Vec::with_capacity(changes.len());
        for change in changes {
            // A change that ends in a refusal may have written something first: undone here, not
            // with the others.
            let mut step = tx.begin().await.map_err(err("objects.savepoint"))?;
            let outcome = self.apply_one(&mut step, change).await?;
            if outcome == Outcome::Done {
                step.commit().await.map_err(err("objects.savepoint"))?;
            } else {
                step.rollback().await.map_err(err("objects.savepoint"))?;
            }
            outcomes.push(outcome);
        }
        tx.commit().await.map_err(err("objects.commit"))?;
        Ok(outcomes)
    }

    fn writers(&self) -> usize {
        self.writers
    }

    async fn buckets(&self) -> Result<Vec<Bucket>> {
        sqlx::query("SELECT name, created_ms FROM blok_object_buckets ORDER BY name")
            .fetch_all(&mut *self.reader().await?)
            .await
            .map_err(err("objects.buckets"))?
            .iter()
            .map(bucket)
            .collect()
    }

    async fn bucket(&self, name: &str) -> Result<Option<Bucket>> {
        sqlx::query("SELECT name, created_ms FROM blok_object_buckets WHERE name = $1")
            .bind(name)
            .fetch_optional(&mut *self.reader().await?)
            .await
            .map_err(err("objects.bucket"))?
            .as_ref()
            .map(bucket)
            .transpose()
    }

    async fn object(&self, bucket: &str, key: &str) -> Result<Option<Object>> {
        // One statement, so that an object replaced in between is read whole, old or new.
        let rows = sqlx::query(
            "SELECT o.object_key, o.size, o.etag, o.headers_json, o.modified_ms, o.blob,
                    p.blob AS part_blob, p.size AS part_size
             FROM blok_object_keys o
             LEFT JOIN blok_object_parts p ON p.parts_of = o.parts_of
             WHERE o.bucket = $1 AND o.object_key = $2
             ORDER BY p.number",
        )
        .bind(bucket)
        .bind(key)
        .fetch_all(&mut *self.reader().await?)
        .await
        .map_err(err("objects.get"))?;
        let Some(first) = rows.first() else {
            return Ok(None);
        };
        let mut found = object(first, bucket)?;
        for row in &rows {
            if let Some(blob) = get::<Option<String>>(row, "part_blob")? {
                let size = unsigned(get(row, "part_size")?);
                found.segments.push(Segment { blob, size });
            }
        }
        Ok(Some(found))
    }

    async fn scan(
        &self,
        bucket: &str,
        from: &From,
        until: Option<&str>,
        limit: u32,
    ) -> Result<Vec<Object>> {
        let (at, from) = match from {
            From::At(key) => (">=", key),
            From::After(key) => (">", key),
        };
        let end = if until.is_some() {
            "AND object_key < $4"
        } else {
            ""
        };
        let sql = format!(
            "SELECT object_key, size, etag, headers_json, modified_ms, blob FROM blok_object_keys
             WHERE bucket = $1 AND object_key {at} $2 {end} ORDER BY object_key LIMIT $3"
        );
        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(bucket)
            .bind(from)
            .bind(i64::from(limit));
        if let Some(until) = until {
            query = query.bind(until);
        }
        query
            .fetch_all(&mut *self.reader().await?)
            .await
            .map_err(err("objects.scan"))?
            .iter()
            .map(|row| object(row, bucket))
            .collect()
    }

    async fn upload(&self, id: &str) -> Result<Option<Upload>> {
        let row = sqlx::query(
            "SELECT id, bucket, object_key, headers_json, started_ms
             FROM blok_object_uploads WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&mut *self.reader().await?)
        .await
        .map_err(err("objects.upload"))?;
        let Some(row) = row else { return Ok(None) };
        Ok(Some(Upload {
            id: get(&row, "id")?,
            bucket: get(&row, "bucket")?,
            key: get(&row, "object_key")?,
            headers: from_json(&get::<String>(&row, "headers_json")?)?,
            started_ms: get(&row, "started_ms")?,
        }))
    }

    async fn parts(&self, upload: &str, after: u32, limit: u32) -> Result<Vec<Part>> {
        sqlx::query(
            "SELECT number, blob, size, etag, modified_ms FROM blok_object_parts
             WHERE parts_of = $1 AND number > $2 ORDER BY number LIMIT $3",
        )
        .bind(upload)
        .bind(i64::from(after))
        .bind(i64::from(limit))
        .fetch_all(&mut *self.reader().await?)
        .await
        .map_err(err("objects.parts"))?
        .iter()
        .map(part)
        .collect()
    }

    async fn stale_uploads(&self, before_ms: i64, limit: u32) -> Result<Vec<String>> {
        sqlx::query_scalar(
            "SELECT id FROM blok_object_uploads WHERE started_ms < $1 ORDER BY started_ms LIMIT $2",
        )
        .bind(before_ms)
        .bind(i64::from(limit))
        .fetch_all(&mut *self.reader().await?)
        .await
        .map_err(err("objects.uploads.stale"))
    }

    async fn add_blob(&self, record: &BlobRecord) -> Result<()> {
        let mut conn = self.store.conn().await?;
        let mut tx = conn.begin().await.map_err(err("objects.begin"))?;
        write_blob(&mut tx, record).await?;
        tx.commit().await.map_err(err("objects.commit"))
    }

    async fn blob(&self, blob: &str) -> Result<Option<BlobRecord>> {
        sqlx::query(
            "SELECT blob, size, placement_json, repair_ms FROM blok_object_blobs WHERE blob = $1",
        )
        .bind(blob)
        .fetch_optional(&mut *self.reader().await?)
        .await
        .map_err(err("objects.blob"))?
        .as_ref()
        .map(blob_record)
        .transpose()
    }

    async fn blobs(&self, after: &str, limit: u32) -> Result<Vec<BlobRecord>> {
        sqlx::query(
            "SELECT blob, size, placement_json, repair_ms FROM blok_object_blobs
             WHERE blob > $1 ORDER BY blob LIMIT $2",
        )
        .bind(after)
        .bind(i64::from(limit))
        .fetch_all(&mut *self.reader().await?)
        .await
        .map_err(err("objects.blobs"))?
        .iter()
        .map(blob_record)
        .collect()
    }

    async fn repairs_due(&self, now_ms: i64, limit: u32) -> Result<Vec<BlobRecord>> {
        sqlx::query(
            "SELECT blob, size, placement_json, repair_ms FROM blok_object_blobs
             WHERE repair_ms IS NOT NULL AND repair_ms <= $1 ORDER BY repair_ms LIMIT $2",
        )
        .bind(now_ms)
        .bind(i64::from(limit))
        .fetch_all(&mut *self.reader().await?)
        .await
        .map_err(err("objects.repairs"))?
        .iter()
        .map(blob_record)
        .collect()
    }

    async fn set_repair(
        &self,
        blob: &str,
        placement: Option<&[String]>,
        at_ms: Option<i64>,
    ) -> Result<()> {
        let placement = placement.map(|p| json(&p)).transpose()?;
        sqlx::query(
            "UPDATE blok_object_blobs SET repair_ms = $2,
                placement_json = COALESCE($3, placement_json) WHERE blob = $1",
        )
        .bind(blob)
        .bind(at_ms)
        .bind(placement)
        .execute(&mut *self.store.conn().await?)
        .await
        .map(drop)
        .map_err(err("objects.repair.set"))
    }

    async fn forget_unused(&self, before_ms: i64, limit: u32) -> Result<Vec<BlobRecord>> {
        // The conditions are in the DELETE itself: on Postgres, a blob that a write or a copy
        // takes up at the same moment is checked again once that transaction is over.
        const UNUSED: &str = "touched_ms < $1
            AND NOT EXISTS (SELECT 1 FROM blok_object_keys k WHERE k.blob = blok_object_blobs.blob)
            AND NOT EXISTS (SELECT 1 FROM blok_object_parts p WHERE p.blob = blok_object_blobs.blob)";
        let sql = format!(
            "DELETE FROM blok_object_blobs
             WHERE blob IN (SELECT blob FROM blok_object_blobs WHERE {UNUSED} LIMIT $2) AND {UNUSED}
             RETURNING blob, size, placement_json, repair_ms"
        );
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(before_ms)
            .bind(i64::from(limit))
            .fetch_all(&mut *self.store.conn().await?)
            .await
            .map_err(err("objects.collect"))?
            .iter()
            .map(blob_record)
            .collect()
    }

    async fn credentials(&self) -> Result<Vec<Credential>> {
        sqlx::query(
            "SELECT access_key, label, buckets_json, read_only, created_ms
             FROM blok_object_credentials ORDER BY created_ms, access_key",
        )
        .fetch_all(&mut *self.reader().await?)
        .await
        .map_err(err("objects.credentials"))?
        .iter()
        .map(credential)
        .collect()
    }

    async fn credential(&self, access_key: &str) -> Result<Option<Credential>> {
        sqlx::query(
            "SELECT access_key, label, buckets_json, read_only, created_ms
             FROM blok_object_credentials WHERE access_key = $1",
        )
        .bind(access_key)
        .fetch_optional(&mut *self.reader().await?)
        .await
        .map_err(err("objects.credential"))?
        .as_ref()
        .map(credential)
        .transpose()
    }

    async fn add_credential(&self, credential: &Credential) -> Result<()> {
        sqlx::query(
            "INSERT INTO blok_object_credentials
                (access_key, label, buckets_json, read_only, created_ms)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(&credential.access_key)
        .bind(&credential.label)
        .bind(credential.buckets.as_ref().map(json).transpose()?)
        .bind(i64::from(credential.read_only))
        .bind(credential.created_ms)
        .execute(&mut *self.store.conn().await?)
        .await
        .map(drop)
        .map_err(err("objects.credential.add"))
    }

    async fn remove_credential(&self, access_key: &str) -> Result<bool> {
        sqlx::query("DELETE FROM blok_object_credentials WHERE access_key = $1")
            .bind(access_key)
            .execute(&mut *self.store.conn().await?)
            .await
            .map(|done| done.rows_affected() > 0)
            .map_err(err("objects.credential.remove"))
    }
}
