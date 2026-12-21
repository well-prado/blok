//! Where alerts and silences live between evaluations and restarts. `blokctl serve` keeps them
//! in the project database (`blok_tsdb_alerts`, `blok_tsdb_silences`, host migration 14 of
//! `blok-store-sql`); [`MemoryAlertStore`] is the one for tests and for `blokctl dev`.

use std::collections::BTreeMap;
use std::sync::Mutex;

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory};

use crate::alert::Alert;
use crate::silence::Silence;

/// Alerts and silences.
#[async_trait]
pub trait AlertStore: Send + Sync {
    /// Every stored alert.
    async fn load_alerts(&self) -> Result<Vec<Alert>, BlokError>;
    /// Writes `upserts` (by rule and fingerprint) and deletes `removed`, in one transaction
    /// where the store has them.
    async fn save_alerts(
        &self,
        upserts: &[Alert],
        removed: &[(String, String)],
    ) -> Result<(), BlokError>;
    /// Every silence, expired ones included until [`AlertStore::delete_expired_silences`].
    async fn list_silences(&self) -> Result<Vec<Silence>, BlokError>;
    /// Creates or replaces a silence (by id). Callers validate it first.
    async fn put_silence(&self, silence: &Silence) -> Result<(), BlokError>;
    /// Ends a silence at `at_ms` (when it ends later; a pending one also starts then, so it never
    /// holds anything); `false` when there is no such silence.
    async fn expire_silence(&self, id: &str, at_ms: i64) -> Result<bool, BlokError>;
    /// Deletes silences that ended before `before_ms`; how many.
    async fn delete_expired_silences(&self, before_ms: i64) -> Result<u64, BlokError>;
}

/// An [`AlertStore`] in memory.
#[derive(Debug, Default)]
pub struct MemoryAlertStore {
    alerts: Mutex<BTreeMap<(String, String), Alert>>,
    silences: Mutex<BTreeMap<String, Silence>>,
}

fn poisoned() -> BlokError {
    BlokError::new(
        "store_poisoned",
        "the in-memory alert store's lock was poisoned",
        "alerting.store",
        ErrorCategory::Internal,
    )
}

#[async_trait]
impl AlertStore for MemoryAlertStore {
    async fn load_alerts(&self) -> Result<Vec<Alert>, BlokError> {
        Ok(self
            .alerts
            .lock()
            .map_err(|_| poisoned())?
            .values()
            .cloned()
            .collect())
    }

    async fn save_alerts(
        &self,
        upserts: &[Alert],
        removed: &[(String, String)],
    ) -> Result<(), BlokError> {
        let mut alerts = self.alerts.lock().map_err(|_| poisoned())?;
        for key in removed {
            alerts.remove(key);
        }
        for alert in upserts {
            alerts.insert(
                (alert.rule.clone(), alert.fingerprint.clone()),
                alert.clone(),
            );
        }
        Ok(())
    }

    async fn list_silences(&self) -> Result<Vec<Silence>, BlokError> {
        Ok(self
            .silences
            .lock()
            .map_err(|_| poisoned())?
            .values()
            .cloned()
            .collect())
    }

    async fn put_silence(&self, silence: &Silence) -> Result<(), BlokError> {
        self.silences
            .lock()
            .map_err(|_| poisoned())?
            .insert(silence.id.clone(), silence.clone());
        Ok(())
    }

    async fn expire_silence(&self, id: &str, at_ms: i64) -> Result<bool, BlokError> {
        let mut silences = self.silences.lock().map_err(|_| poisoned())?;
        let Some(silence) = silences.get_mut(id) else {
            return Ok(false);
        };
        if silence.ends_at > at_ms {
            silence.starts_at = silence.starts_at.min(at_ms);
            silence.ends_at = at_ms;
            silence.updated_at = at_ms;
        }
        Ok(true)
    }

    async fn delete_expired_silences(&self, before_ms: i64) -> Result<u64, BlokError> {
        let mut silences = self.silences.lock().map_err(|_| poisoned())?;
        let before = silences.len();
        silences.retain(|_, s| s.ends_at >= before_ms);
        Ok(u64::try_from(before - silences.len()).unwrap_or(u64::MAX))
    }
}
