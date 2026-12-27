//! `blokctl studio keys add | ls | rm`: the keys that open the Studio of a server (BLOK-454), in the
//! database `migrate` reads: `--db`, else `DATABASE_URL`, else `.blok/dev.sqlite`.

use std::fmt::Write as _;
use std::path::Path;

use blok_domain::{BlokError, ErrorCategory};
use blok_engine::studio_access::{
    Permission, StudioAccess, StudioAct, StudioKey, ends_at, random_hex, secret_hash,
};
use blok_store_sql::SqlStore;
use serde_json::json;

use super::migrate::open;
use super::queue::now_ms;
use crate::StudioKeyAction;

/// Who the record says made or cancelled a key here: whoever may write the app's database.
const WHO: &str = "blokctl";

fn invalid(message: String) -> BlokError {
    BlokError::new(
        "invalid_key",
        message,
        "studio.keys",
        ErrorCategory::Validation,
    )
}

pub async fn cmd_studio_keys(dir: &Path, action: StudioKeyAction) -> Result<String, BlokError> {
    match action {
        StudioKeyAction::Add {
            name,
            can,
            expires,
            db,
            json,
        } => {
            let now = now_ms();
            let can = permissions(&can)?;
            let ends = ends_at(&expires, now)?;
            let (key, secret) = StudioKey::new(&name, &can, ends, Some(WHO.to_owned()), now)?;
            let (store, label) = open(dir, db.as_deref()).await?;
            let added = add(&store, &key, &secret).await;
            store.close().await;
            added?;
            Ok(if json {
                format!("{}\n", json!({ "key": key, "secret": secret }))
            } else {
                made(&key, &secret, &label)
            })
        }
        StudioKeyAction::Ls { db, json } => {
            let (store, label) = open(dir, db.as_deref()).await?;
            let keys = store.keys().await;
            store.close().await;
            let keys = keys?;
            Ok(if json {
                format!("{}\n", json!({ "keys": keys }))
            } else {
                listed(&keys, &label, now_ms())
            })
        }
        StudioKeyAction::Rm { id, db } => {
            let (store, _) = open(dir, db.as_deref()).await?;
            let cancelled = cancel(&store, &id).await;
            store.close().await;
            if cancelled? {
                return Ok(format!("Cancelled {id}. It opens nothing any more.\n"));
            }
            Err(invalid(format!(
                "No open key {id}. `blokctl studio keys ls` lists them."
            )))
        }
    }
}

fn permissions(asked: &[String]) -> Result<Vec<Permission>, BlokError> {
    let one = |text: &String| {
        Permission::parse(text.trim()).ok_or_else(|| {
            let known = Permission::ALL.map(Permission::as_str).join(", ");
            invalid(format!(
                "There is no permission \"{text}\". A key may {known}."
            ))
        })
    };
    asked.iter().map(one).collect()
}

async fn add(store: &SqlStore, key: &StudioKey, secret: &str) -> Result<(), BlokError> {
    record(store, "studio keys add", &key.id, 201).await?;
    store.add_key(key, &secret_hash(secret)).await
}

async fn cancel(store: &SqlStore, id: &str) -> Result<bool, BlokError> {
    let cancelled = store.cancel_key(id, Some(WHO), now_ms()).await?;
    if cancelled {
        record(store, "studio keys rm", id, 200).await?;
    }
    Ok(cancelled)
}

async fn record(store: &SqlStore, action: &str, id: &str, status: u16) -> Result<(), BlokError> {
    let act = StudioAct {
        id: random_hex()?,
        at_ms: now_ms(),
        who: WHO.to_owned(),
        key_id: None,
        action: action.to_owned(),
        target: id.to_owned(),
        status: Some(status),
    };
    store.begin_act(&act).await
}

fn can(key: &StudioKey) -> String {
    let can: Vec<&str> = key.can.iter().map(|p| p.as_str()).collect();
    can.join(", ")
}

fn days_left(key: &StudioKey, now_ms: u64) -> String {
    key.expires_at_ms.map_or_else(
        || "never expires".to_owned(),
        |at| {
            let left = at.saturating_sub(now_ms).div_ceil(3_600_000);
            if left > 48 {
                format!("{} days left", left / 24)
            } else {
                format!("{left} hours left")
            }
        },
    )
}

fn made(key: &StudioKey, secret: &str, label: &str) -> String {
    format!(
        "{secret}\n\nThis is the only time it is shown. Give it to {} and sign in with it in Studio.\n  {}  may {}  {}  ({label})\n",
        key.name,
        key.id,
        can(key),
        days_left(key, key.created_at_ms),
    )
}

fn listed(keys: &[StudioKey], label: &str, now_ms: u64) -> String {
    if keys.is_empty() {
        return format!("No keys ({label}). `blokctl studio keys add --name <who>` makes one.\n");
    }
    let mut out = format!("Studio keys ({label}):\n");
    for key in keys {
        let state = if key.cancelled_at_ms.is_some() {
            "cancelled".to_owned()
        } else if key.opens(now_ms) {
            days_left(key, now_ms)
        } else {
            "expired".to_owned()
        };
        let _ = writeln!(out, "  {}  {}  may {}  {state}", key.id, key.name, can(key));
    }
    out
}
