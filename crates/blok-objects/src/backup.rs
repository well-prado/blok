//! A backup is a folder: every blob in the store's own format, and `index.ndjson` with the
//! buckets, access keys and objects. Taking one again copies only the blobs that are new.
//!
//! The root key is not in it: without it (`BLOK_OBJECTS_ROOT_KEY` or `root.key`), restored
//! access keys have other secrets.

use std::collections::HashSet;
use std::fs::File;
use std::io::{BufRead as _, BufReader, BufWriter};
use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::StoreError;
use crate::cluster::Cluster;
use crate::index::{Change, From, ObjectIndex, Outcome};
use crate::local::LocalStore;
use crate::model::{BlobRecord, Bucket, Credential, Object};
use crate::replica::{Health, Replica as _};

const PAGE: u32 = 500;
const INDEX: &str = "index.ndjson";

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Line {
    Bucket(Bucket),
    Key(Credential),
    Object(Object),
    /// The last line: a file without it was cut.
    End {
        objects: u64,
    },
}

/// What a backup or a restore went through.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Summary {
    pub buckets: u64,
    pub objects: u64,
    /// Blobs copied; the others were there already.
    pub blobs: u64,
}

fn write_line(out: &mut impl std::io::Write, line: &Line) -> Result<(), StoreError> {
    let mut raw = serde_json::to_vec(line).map_err(std::io::Error::from)?;
    raw.push(b'\n');
    Ok(out.write_all(&raw)?)
}

/// Writes the store to `dir` while it serves. Each object is as it was when its turn came.
pub async fn backup(
    index: &Arc<dyn ObjectIndex>,
    cluster: &Cluster,
    dir: &Path,
) -> Result<Summary, StoreError> {
    let blobs = LocalStore::open(dir)?;
    let tmp = dir.join(format!("{INDEX}.tmp"));
    let mut out = BufWriter::new(File::create(&tmp)?);
    let (mut summary, mut seen) = (Summary::default(), HashSet::new());
    for credential in index.credentials().await? {
        write_line(&mut out, &Line::Key(credential))?;
    }
    for bucket in index.buckets().await? {
        let name = bucket.name.clone();
        write_line(&mut out, &Line::Bucket(bucket))?;
        summary.buckets += 1;
        let mut from = From::At(String::new());
        loop {
            let page = index.scan(&name, &from, None, PAGE).await?;
            let Some(last) = page.last() else { break };
            from = From::After(last.key.clone());
            for listed in page {
                // Again, with its segments; deleted since: left out.
                let Some(object) = index.object(&name, &listed.key).await? else {
                    continue;
                };
                for segment in &object.segments {
                    if seen.insert(segment.blob.clone())
                        && copy_new(index, cluster, &blobs, &segment.blob).await?
                    {
                        summary.blobs += 1;
                    }
                }
                write_line(&mut out, &Line::Object(object))?;
                summary.objects += 1;
            }
        }
    }
    let objects = summary.objects;
    write_line(&mut out, &Line::End { objects })?;
    let file = out
        .into_inner()
        .map_err(|e| StoreError::Io(e.into_error()))?;
    file.sync_all()?;
    // The old index stays until the new one, and every blob it names, is on disk.
    std::fs::rename(&tmp, dir.join(INDEX))?;
    File::open(dir)?.sync_all()?;
    Ok(summary)
}

/// Copies a blob the backup does not have whole. Every copy is checked against its name.
async fn copy_new(
    index: &Arc<dyn ObjectIndex>,
    cluster: &Cluster,
    blobs: &LocalStore,
    blob: &str,
) -> Result<bool, StoreError> {
    if blobs.check(blob, true).await? == Health::Ok {
        return Ok(false);
    }
    let record = index.blob(blob).await?.ok_or(StoreError::Missing)?;
    cluster.copy_to(blob, &record.placement, blobs).await?;
    Ok(true)
}

/// Fills an empty store from a backup.
pub async fn restore(
    index: &Arc<dyn ObjectIndex>,
    cluster: &Arc<Cluster>,
    dir: &Path,
) -> Result<Summary, StoreError> {
    let refuse = |why: &str| Err(StoreError::Replica(why.to_owned()));
    if !index.buckets().await?.is_empty() {
        return refuse("a backup is restored to an empty store, and this one has buckets");
    }
    if !dir.join(INDEX).is_file() {
        return refuse("the folder has no index.ndjson: it is not a backup");
    }
    let mut lines = Vec::new();
    for line in BufReader::new(File::open(dir.join(INDEX))?).lines() {
        let line: Line = serde_json::from_str(&line?).map_err(std::io::Error::from)?;
        lines.push(line);
    }
    // Checked before anything is written.
    let objects = lines
        .iter()
        .filter(|l| matches!(l, Line::Object(_)))
        .count() as u64;
    if !matches!(lines.last(), Some(Line::End { objects: n }) if *n == objects) {
        return refuse("index.ndjson is cut: the backup did not finish");
    }
    let blobs = LocalStore::open(dir)?;
    let source = Arc::new(Cluster::new(
        vec![crate::cluster::Member {
            name: "backup".to_owned(),
            zone: "backup".to_owned(),
            replica: Arc::new(blobs),
        }],
        1,
    )?);
    let mut summary = Summary::default();
    let mut seen = HashSet::new();
    for line in lines {
        match line {
            Line::Key(credential) => {
                if index.credential(&credential.access_key).await?.is_none() {
                    index.add_credential(&credential).await?;
                }
            }
            Line::Bucket(bucket) => {
                apply(index, Change::CreateBucket(bucket)).await?;
                summary.buckets += 1;
            }
            Line::Object(object) => {
                summary.blobs += restore_object(index, cluster, &source, object, &mut seen).await?;
                summary.objects += 1;
            }
            Line::End { .. } => {}
        }
    }
    Ok(summary)
}

async fn apply(index: &Arc<dyn ObjectIndex>, change: Change) -> Result<(), StoreError> {
    match index.apply(&[change]).await?.first() {
        Some(Outcome::Done) => Ok(()),
        other => Err(StoreError::Replica(format!("restore: {other:?}"))),
    }
}

/// Writes the object's blobs through the store's own replicas, then the object.
async fn restore_object(
    index: &Arc<dyn ObjectIndex>,
    cluster: &Cluster,
    source: &Cluster,
    object: Object,
    seen: &mut HashSet<String>,
) -> Result<u64, StoreError> {
    let from = ["backup".to_owned()];
    let mut copied = 0;
    for segment in &object.segments {
        if !seen.insert(segment.blob.clone()) {
            continue;
        }
        let written = source.pour(&segment.blob, &from, cluster).await?;
        let all = match written.rest {
            Some(rest) => rest.await.unwrap_or(false),
            None => true,
        };
        let record = BlobRecord {
            blob: written.blob,
            size: written.size,
            placement: written.placement,
            needs_repair: written.short || !all,
        };
        index.add_blob(&record).await?;
        copied += 1;
    }
    let change = Change::PutObject {
        object: Box::new(object),
        blob: None,
        only_if_absent: true,
    };
    apply(index, change).await?;
    Ok(copied)
}
