//! `blokctl objects`: BLOK's S3-compatible object storage (CLOUD-18, `docs/guides/objects.md`).

use std::fmt::Write as _;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use blok_domain::{BlokError, ErrorCategory};
use blok_objects::cluster::{Cluster, Member};
use blok_objects::index::{Change, ObjectIndex, Outcome};
use blok_objects::keys::{RootKey, new_access_key};
use blok_objects::local::LocalStore;
use blok_objects::maintenance::{Maintenance, Schedule};
use blok_objects::model::{Bucket, Credential};
use blok_objects::remote::RemoteReplica;
use blok_objects::replica::Replica;
use blok_objects::s3::{Options, Service};
use blok_objects::serve::{ServeOptions, serve, serve_router};
use blok_objects::{StoreError, backup, now_ms, replica_api};
use blok_store_sql::SqlObjects;
use clap::{Args, Subcommand};
use tokio::sync::watch;

/// The token between a store and its replicas on other hosts.
pub const REPLICA_TOKEN_ENV: &str = "BLOK_OBJECTS_REPLICA_TOKEN";

/// The index's database, for a URL with a password.
pub const DB_ENV: &str = "BLOK_OBJECTS_DB";

/// `blokctl objects …`
#[derive(Debug, Subcommand)]
pub enum ObjectsAction {
    /// Serve the S3 API: put, get, head, delete, copy, list, multipart uploads, presigned URLs.
    Serve(Box<ServeArgs>),
    /// Keep blobs for a store on another host (`--replica name=http://..` there). Not S3: put it on a private network, with the same `BLOK_OBJECTS_REPLICA_TOKEN` on both sides.
    Replica {
        /// The folder of the blobs.
        #[arg(long)]
        data: PathBuf,
        #[arg(long, default_value = "127.0.0.1:9002")]
        listen: SocketAddr,
    },
    /// Create, list and remove buckets.
    Buckets {
        #[command(subcommand)]
        action: BucketsAction,
    },
    /// Create, list and remove access keys.
    Keys {
        #[command(subcommand)]
        action: KeysAction,
    },
    /// Read and check every copy of every blob now, and repair what is broken. Stop the store first: it does this by itself every week.
    Scrub {
        #[command(flatten)]
        store: StoreArgs,
        /// Only look whether the copies are there, without reading them.
        #[arg(long)]
        shallow: bool,
    },
    /// Copy the store to a folder, while it serves: every blob, checked, and the index. Run again, it copies only what is new.
    Backup {
        #[command(flatten)]
        store: StoreArgs,
        #[arg(long)]
        out: PathBuf,
    },
    /// Fill an empty store from a backup.
    Restore {
        #[command(flatten)]
        store: StoreArgs,
        #[arg(long)]
        from: PathBuf,
    },
}

/// Which store.
#[derive(Debug, Clone, Args)]
pub struct IndexArgs {
    /// The store's folder: the root key, the index (without `--db`) and the blobs (without `--replica`).
    #[arg(long)]
    pub data: PathBuf,
    /// The index's database, `postgres://..` or `sqlite://..` (default: `BLOK_OBJECTS_DB`, else `<data>/index.sqlite`).
    #[arg(long)]
    pub db: Option<String>,
}

/// Which store, with its replicas.
#[derive(Debug, Clone, Args)]
pub struct StoreArgs {
    #[command(flatten)]
    pub index: IndexArgs,
    /// A replica, `[zone/]name=<folder or http://host:port>`; once for each. Default: one, in `<data>/blobs`.
    #[arg(long = "replica")]
    pub replicas: Vec<String>,
    /// Copies of each blob, on replicas of different zones when there are enough. A write is acknowledged once 2 are on disk.
    #[arg(long, default_value_t = 3)]
    pub copies: usize,
}

#[derive(Debug, Clone, Args)]
pub struct ServeArgs {
    #[command(flatten)]
    pub store: StoreArgs,
    #[arg(long, default_value = "127.0.0.1:9000")]
    pub listen: SocketAddr,
    /// Also serve `/-/metrics` (Prometheus) and `/-/status` here, without a password: a private address.
    #[arg(long)]
    pub admin: Option<SocketAddr>,
    /// The region `GetBucketLocation` answers. Signatures may name any.
    #[arg(long, default_value = "us-east-1")]
    pub region: String,
    /// Also take `<bucket>.<domain>` addresses.
    #[arg(long)]
    pub domain: Option<String>,
    /// The origin browsers may use presigned URLs from; empty for none.
    #[arg(long, default_value = "*")]
    pub cors_origin: String,
    /// Hours a blob nothing refers to is kept, and the longest a download of a replaced object can go on.
    #[arg(long, default_value_t = 24, value_parser = clap::value_parser!(u64).range(1..=8760))]
    pub keep_unused_hours: u64,
}

#[derive(Debug, Subcommand)]
pub enum BucketsAction {
    Ls {
        #[command(flatten)]
        index: IndexArgs,
        #[arg(long)]
        json: bool,
    },
    Add {
        name: String,
        #[command(flatten)]
        index: IndexArgs,
    },
    /// Only an empty one.
    Rm {
        name: String,
        #[command(flatten)]
        index: IndexArgs,
    },
}

#[derive(Debug, Subcommand)]
pub enum KeysAction {
    Ls {
        #[command(flatten)]
        index: IndexArgs,
        #[arg(long)]
        json: bool,
    },
    /// Prints the access key and its secret.
    Add {
        #[command(flatten)]
        index: IndexArgs,
        /// Only these buckets; without it, all of them, and it may create and delete buckets.
        #[arg(long = "bucket")]
        buckets: Vec<String>,
        #[arg(long)]
        read_only: bool,
        /// What it is for.
        #[arg(long, default_value = "")]
        label: String,
        #[arg(long)]
        json: bool,
    },
    /// Stops working within 10 seconds on a running store.
    Rm {
        access_key: String,
        #[command(flatten)]
        index: IndexArgs,
    },
}

fn fail(code: &str, message: impl Into<String>) -> BlokError {
    BlokError::new(code, message, "cli.objects", ErrorCategory::Configuration)
}

fn store_error(e: StoreError) -> BlokError {
    match e {
        StoreError::Index(e) => e,
        e => fail("objects_failed", e.to_string()),
    }
}

async fn open_index(args: &IndexArgs) -> Result<Arc<dyn ObjectIndex>, BlokError> {
    std::fs::create_dir_all(&args.data)
        .map_err(|e| fail("objects_data", format!("{}: {e}", args.data.display())))?;
    let url = args
        .db
        .clone()
        .or_else(|| std::env::var(DB_ENV).ok())
        .unwrap_or_else(|| {
            format!(
                "sqlite://{}?mode=rwc",
                args.data.join("index.sqlite").display()
            )
        });
    Ok(Arc::new(SqlObjects::connect(&url, 16).await?))
}

fn replica_token() -> Result<String, BlokError> {
    std::env::var(REPLICA_TOKEN_ENV)
        .ok()
        .filter(|t| t.len() >= 32)
        .ok_or_else(|| {
            fail(
                "objects_replica_token",
                format!("{REPLICA_TOKEN_ENV} must hold at least 32 characters, the same on the store and its replicas"),
            )
        })
}

/// `[zone/]name=<folder or URL>`; `open` opens a folder.
fn parse_member(
    text: &str,
    open: fn(&Path) -> Result<LocalStore, StoreError>,
) -> Result<Member, BlokError> {
    let bad = || {
        fail(
            "objects_replica",
            format!("--replica {text:?} is not [zone/]name=<folder or http://host:port>"),
        )
    };
    let (label, place) = text.split_once('=').ok_or_else(bad)?;
    let (zone, name) = label.split_once('/').unwrap_or((label, label));
    let plain = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    if !plain(zone) || !plain(name) || place.is_empty() {
        return Err(bad());
    }
    let replica: Arc<dyn Replica> = if place.starts_with("http://") || place.starts_with("https://")
    {
        Arc::new(RemoteReplica::new(place, &replica_token()?).map_err(store_error)?)
    } else {
        Arc::new(open(Path::new(place)).map_err(store_error)?)
    };
    Ok(Member {
        name: name.to_owned(),
        zone: zone.to_owned(),
        replica,
    })
}

fn open_cluster(
    args: &StoreArgs,
    open: fn(&Path) -> Result<LocalStore, StoreError>,
) -> Result<Arc<Cluster>, BlokError> {
    let members = if args.replicas.is_empty() {
        let place = args.index.data.join("blobs");
        vec![parse_member(&format!("local={}", place.display()), open)?]
    } else {
        args.replicas
            .iter()
            .map(|r| parse_member(r, open))
            .collect::<Result<_, _>>()?
    };
    Cluster::new(members, args.copies)
        .map(Arc::new)
        .map_err(store_error)
}

async fn open_store(args: &StoreArgs) -> Result<(Arc<dyn ObjectIndex>, Arc<Cluster>), BlokError> {
    let cluster = open_cluster(args, LocalStore::open)?;
    cluster.refresh().await;
    Ok((open_index(&args.index).await?, cluster))
}

/// A signal that turns true on SIGTERM or Ctrl-C.
fn stop_signal() -> watch::Receiver<bool> {
    let (tx, rx) = watch::channel(false);
    tokio::spawn(async move {
        crate::commands::dev::shutdown_signal().await;
        let _ = tx.send(true);
    });
    rx
}

/// Runs one `blokctl objects` action; answers what to print.
pub async fn cmd_objects(action: ObjectsAction) -> Result<String, BlokError> {
    match action {
        ObjectsAction::Serve(args) => cmd_serve(*args).await,
        ObjectsAction::Replica { data, listen } => {
            let router = replica_api::router(
                LocalStore::open(&data).map_err(store_error)?,
                &replica_token()?,
            );
            eprintln!("[objects] replica of {} on {listen}", data.display());
            serve_router(listen, router, stop_signal())
                .await
                .map_err(store_error)?;
            Ok("replica stopped\n".to_owned())
        }
        ObjectsAction::Buckets { action } => cmd_buckets(action).await,
        ObjectsAction::Keys { action } => cmd_keys(action).await,
        ObjectsAction::Scrub { store, shallow } => {
            let (index, cluster) = open_store(&store).await?;
            let jobs = Maintenance { index, cluster };
            let report = jobs.scrub(!shallow).await.map_err(store_error)?;
            let text = format!(
                "{} blobs checked, {} broken, {} repaired\n",
                report.checked, report.broken, report.repaired
            );
            if report.broken == report.repaired {
                Ok(text)
            } else {
                Err(fail("objects_broken", text.trim_end()))
            }
        }
        ObjectsAction::Backup { store, out } => {
            // The store may be running.
            let cluster = open_cluster(&store, LocalStore::open_to_read)?;
            cluster.refresh().await;
            let index = open_index(&store.index).await?;
            let done = backup::backup(&index, &cluster, &out)
                .await
                .map_err(store_error)?;
            Ok(format!(
                "{} buckets and {} objects in {}, {} blobs copied\nKeep the root key ({}) apart from it: without it the access keys get other secrets.\n",
                done.buckets,
                done.objects,
                out.display(),
                done.blobs,
                store.index.data.join("root.key").display()
            ))
        }
        ObjectsAction::Restore { store, from } => {
            let (index, cluster) = open_store(&store).await?;
            let done = backup::restore(&index, &cluster, &from)
                .await
                .map_err(store_error)?;
            Ok(format!(
                "{} buckets, {} objects and {} blobs restored\n",
                done.buckets, done.objects, done.blobs
            ))
        }
    }
}

async fn cmd_serve(args: ServeArgs) -> Result<String, BlokError> {
    let (index, cluster) = open_store(&args.store).await?;
    let root = RootKey::load(&args.store.index.data).map_err(store_error)?;
    eprintln!(
        "[objects] S3 API on http://{}: {} copies on {} replicas, acknowledged by {}",
        args.listen,
        cluster.copies(),
        cluster.members().len(),
        cluster.quorum()
    );
    if index.credentials().await?.is_empty() {
        eprintln!(
            "[objects] no access key yet: blokctl objects keys add --data {}",
            args.store.index.data.display()
        );
    }
    let options = Options {
        region: args.region,
        domain: args.domain.map(|d| d.to_ascii_lowercase()),
        cors_origin: Some(args.cors_origin).filter(|o| !o.is_empty()),
    };
    let service = Service::new(index, cluster, root, options);
    let serve_options = ServeOptions {
        listen: args.listen,
        admin: args.admin,
        schedule: Schedule {
            unused_after: Duration::from_hours(args.keep_unused_hours),
            ..Schedule::default()
        },
        scrub_state: args.store.index.data.join("scrub.json"),
    };
    serve(service, serve_options, stop_signal())
        .await
        .map_err(store_error)?;
    Ok("object store stopped\n".to_owned())
}

async fn cmd_buckets(action: BucketsAction) -> Result<String, BlokError> {
    match action {
        BucketsAction::Ls { index, json } => {
            let buckets = open_index(&index).await?.buckets().await?;
            if json {
                return to_json(&buckets);
            }
            Ok(buckets
                .iter()
                .fold(String::new(), |out, b| out + &b.name + "\n"))
        }
        BucketsAction::Add { name, index } => {
            if !blok_objects::s3::valid_bucket_name(&name) {
                return Err(fail(
                    "objects_bucket_name",
                    "A bucket's name is 3 to 63 lower-case letters, digits, dots and hyphens.",
                ));
            }
            let created_ms = now_ms();
            let bucket = Bucket {
                name: name.clone(),
                created_ms,
            };
            change(&index, Change::CreateBucket(bucket)).await?;
            Ok(format!("bucket {name} created\n"))
        }
        BucketsAction::Rm { name, index } => {
            change(&index, Change::DeleteBucket(name.clone())).await?;
            Ok(format!("bucket {name} removed\n"))
        }
    }
}

async fn change(index: &IndexArgs, change: Change) -> Result<(), BlokError> {
    let outcome = open_index(index).await?.apply(&[change]).await?;
    match outcome.first() {
        Some(Outcome::Done) => Ok(()),
        Some(Outcome::BucketExists) => Err(fail("objects_bucket_exists", "The bucket exists.")),
        Some(Outcome::NoBucket) => Err(fail("objects_no_bucket", "There is no such bucket.")),
        Some(Outcome::BucketNotEmpty) => Err(fail(
            "objects_bucket_not_empty",
            "The bucket holds objects or open uploads.",
        )),
        other => Err(BlokError::unexpected(format!("{other:?}"), "cli.objects")),
    }
}

async fn cmd_keys(action: KeysAction) -> Result<String, BlokError> {
    match action {
        KeysAction::Ls { index, json } => {
            let keys = open_index(&index).await?.credentials().await?;
            if json {
                return to_json(&keys);
            }
            let mut out = String::new();
            for key in keys {
                let reach = key
                    .buckets
                    .map_or("all buckets".to_owned(), |b| b.join(","));
                let mode = if key.read_only { "read" } else { "read-write" };
                let _ = writeln!(out, "{}  {mode}  {reach}  {}", key.access_key, key.label);
            }
            Ok(out)
        }
        KeysAction::Add {
            index,
            buckets,
            read_only,
            label,
            json,
        } => {
            let root = RootKey::load(&index.data).map_err(store_error)?;
            let credential = Credential {
                access_key: new_access_key().map_err(store_error)?,
                label,
                buckets: (!buckets.is_empty()).then_some(buckets),
                read_only,
                created_ms: now_ms(),
            };
            open_index(&index)
                .await?
                .add_credential(&credential)
                .await?;
            let secret = root.secret(&credential.access_key);
            if json {
                return to_json(&serde_json::json!({
                    "accessKeyId": credential.access_key,
                    "secretAccessKey": secret,
                }));
            }
            Ok(format!(
                "accessKeyId     {}\nsecretAccessKey {secret}\n",
                credential.access_key
            ))
        }
        KeysAction::Rm { access_key, index } => {
            if open_index(&index)
                .await?
                .remove_credential(&access_key)
                .await?
            {
                Ok(format!("{access_key} removed\n"))
            } else {
                Err(fail("objects_no_key", "There is no such access key."))
            }
        }
    }
}

fn to_json(value: &impl serde::Serialize) -> Result<String, BlokError> {
    serde_json::to_string_pretty(value)
        .map(|text| text + "\n")
        .map_err(|e| BlokError::unexpected(e.to_string(), "cli.objects"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replicas_from_the_command_line() {
        let dir = tempfile::tempdir().unwrap();
        let member = parse_member(
            &format!("rack1/disk-a={}", dir.path().display()),
            LocalStore::open,
        )
        .unwrap();
        assert_eq!(
            (member.zone.as_str(), member.name.as_str()),
            ("rack1", "disk-a")
        );
        assert!(member.replica.is_local());
        for bad in ["x", "=y", "a b=/tmp/x", "a/=/tmp/x", "a="] {
            assert!(parse_member(bad, LocalStore::open).is_err(), "{bad}");
        }
    }
}
