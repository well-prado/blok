//! The task that keeps every configured certificate issued and renewed.

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use instant_acme::Account;
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use serde::Serialize;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use crate::acme::challenge::{ChallengeStore, MemoryChallenges};
use crate::acme::store::{CertStore, StoredCert};
use crate::acme::validity::validity;
use crate::acme::{AcmeConfig, AcmeError, client};
use crate::proxy::Proxy;
use crate::tls::{CertEntry, CertTable, TlsCerts};

/// The longest the task sleeps before it looks at the clock again.
const MAX_SLEEP: Duration = Duration::from_hours(1);
/// The shortest, so a certificate already due never spins the task.
const MIN_SLEEP: Duration = Duration::from_millis(100);

/// One certificate as a status panel shows it. Times are unix seconds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CertStatus {
    /// Its hostnames, normalized.
    pub names: Vec<String>,
    /// The served certificate's `notBefore`, if one is served.
    pub not_before: Option<i64>,
    /// The served certificate's `notAfter`, if one is served.
    pub not_after: Option<i64>,
    /// When it will be renewed: two thirds into its lifetime.
    pub renew_at: Option<i64>,
    /// The last attempt's error; cleared by a success.
    pub last_error: Option<String>,
    /// Failed attempts since the last success.
    pub failures: u32,
    /// When the next attempt after a failure is due.
    pub retry_at: Option<i64>,
    /// Certificates this process issued for it.
    pub issued: u32,
}

struct Slot {
    names: Vec<String>,
    cert: Option<StoredCert>,
    window: Option<(i64, i64)>,
    last_error: Option<String>,
    failures: u32,
    /// Unix ms before which no attempt is made (backoff).
    not_before_ms: i64,
    forced: bool,
    issued: u32,
}

impl Slot {
    fn renew_at(&self) -> Option<i64> {
        self.window.map(|(nb, na)| nb + (na - nb) * 2 / 3)
    }

    /// Unix ms at which this slot wants an attempt.
    fn due_ms(&self) -> i64 {
        let wanted = match (self.forced, self.renew_at()) {
            (false, Some(renew)) if self.cert.is_some() => renew.saturating_mul(1000),
            _ => 0,
        };
        wanted.max(self.not_before_ms)
    }

    fn status(&self) -> CertStatus {
        CertStatus {
            names: self.names.clone(),
            not_before: self.window.map(|w| w.0),
            not_after: self.window.map(|w| w.1),
            renew_at: self.renew_at(),
            last_error: self.last_error.clone(),
            failures: self.failures,
            retry_at: (self.failures > 0).then_some(self.not_before_ms / 1000),
            issued: self.issued,
        }
    }
}

struct State {
    slots: Vec<Slot>,
    static_entries: Vec<CertEntry>,
}

struct Shared {
    config: AcmeConfig,
    certs: TlsCerts,
    challenges: Arc<dyn ChallengeStore>,
    store: CertStore,
    state: Mutex<State>,
    wake: Notify,
}

/// Keeps the configured certificates issued and renewed, and serves them through a
/// [`TlsCerts`]. Cheap to clone; clones share the task's state.
///
/// The manager owns the SNI table of the [`TlsCerts`] it is given: it replaces it whole with its
/// own certificates plus those given to [`AcmeManager::set_static_certs`].
#[derive(Clone)]
pub struct AcmeManager {
    shared: Arc<Shared>,
}

impl fmt::Debug for AcmeManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AcmeManager")
            .field("directory_url", &self.shared.config.directory_url)
            .field("status", &self.status())
            .finish_non_exhaustive()
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The leaf's validity window, read from the first PEM certificate of `cert`.
fn leaf_window(cert: &StoredCert) -> Result<(i64, i64), AcmeError> {
    let leaf = CertificateDer::pem_slice_iter(cert.chain_pem.as_bytes())
        .next()
        .and_then(Result::ok)
        .ok_or_else(|| AcmeError::Acme("the CA returned no certificate".to_owned()))?;
    validity(&leaf).ok_or_else(|| AcmeError::Acme("unreadable certificate validity".to_owned()))
}

impl AcmeManager {
    /// A manager answering challenges from memory ([`MemoryChallenges`]) through `proxy` and
    /// `certs`. Serves at once what the store holds; call [`AcmeManager::spawn`] to order the rest.
    pub fn new(config: AcmeConfig, certs: TlsCerts, proxy: &Proxy) -> Result<Self, AcmeError> {
        Self::with_challenge_store(config, certs, proxy, Arc::new(MemoryChallenges::new()))
    }

    /// [`AcmeManager::new`] with another challenge store (one a control plane shares between
    /// routers). It is installed in `proxy` (HTTP-01) and `certs` (TLS-ALPN-01).
    pub fn with_challenge_store(
        config: AcmeConfig,
        certs: TlsCerts,
        proxy: &Proxy,
        challenges: Arc<dyn ChallengeStore>,
    ) -> Result<Self, AcmeError> {
        let sets = config.normalized_domains()?;
        if !config.directory_url.starts_with("https://") {
            return Err(AcmeError::Config(
                "the directory URL must be https://".to_owned(),
            ));
        }
        let store = CertStore::open(&config.store_dir)?;
        let stored = store.load_all()?;
        let slots = sets.into_iter().map(|names| slot(names, &stored)).collect();
        proxy.set_acme_challenges(challenges.clone());
        certs.set_acme_challenges(challenges.clone());
        let manager = Self {
            shared: Arc::new(Shared {
                config,
                certs,
                challenges,
                store,
                state: Mutex::new(State {
                    slots,
                    static_entries: Vec::new(),
                }),
                wake: Notify::new(),
            }),
        };
        manager.rebuild()?;
        Ok(manager)
    }

    /// Certificates served beside the ACME ones (uploaded by hand); the table is rebuilt now.
    pub fn set_static_certs(&self, entries: Vec<CertEntry>) -> Result<(), AcmeError> {
        let mut state = lock(&self.shared.state);
        let table = table(&entries, &state.slots, None)?;
        state.static_entries = entries;
        self.shared.certs.replace(table);
        Ok(())
    }

    fn rebuild(&self) -> Result<(), AcmeError> {
        let state = lock(&self.shared.state);
        let table = table(&state.static_entries, &state.slots, None)?;
        self.shared.certs.replace(table);
        Ok(())
    }

    /// Every certificate's status, in configuration order.
    pub fn status(&self) -> Vec<CertStatus> {
        lock(&self.shared.state)
            .slots
            .iter()
            .map(Slot::status)
            .collect()
    }

    /// Renews the certificate serving `host` now, whatever its age; `false` if none is
    /// configured for it.
    pub fn force_renewal(&self, host: &str) -> bool {
        let host = host.to_ascii_lowercase();
        let found = {
            let mut state = lock(&self.shared.state);
            let slot = state.slots.iter_mut().find(|s| s.names.contains(&host));
            slot.map(|slot| {
                slot.forced = true;
                slot.not_before_ms = 0;
            })
            .is_some()
        };
        if found {
            self.shared.wake.notify_one();
        }
        found
    }

    /// Starts the task that orders and renews; it runs until the handle is aborted.
    pub fn spawn(&self) -> JoinHandle<()> {
        let shared = self.shared.clone();
        tokio::spawn(async move { run(&shared).await })
    }
}

/// A slot for `names`, with the stored certificate for the same names if it still passes the
/// table's checks.
fn slot(names: Vec<String>, stored: &[StoredCert]) -> Slot {
    let mut slot = Slot {
        names,
        cert: None,
        window: None,
        last_error: None,
        failures: 0,
        not_before_ms: 0,
        forced: false,
        issued: 0,
    };
    let Some(cert) = stored.iter().find(|c| same_names(&c.names, &slot.names)) else {
        return slot;
    };
    let checked = CertTable::new()
        .with_cert(&cert.entry())
        .map_err(AcmeError::from)
        .and_then(|_| leaf_window(cert));
    match checked {
        Ok(window) => {
            slot.window = Some(window);
            slot.cert = Some(cert.clone());
        }
        Err(err) => {
            tracing::warn!(names = ?slot.names, error = %err, "stored certificate not served");
            slot.last_error = Some(format!("stored certificate not served: {err}"));
        }
    }
    slot
}

fn same_names(a: &[String], b: &[String]) -> bool {
    let norm = |names: &[String]| {
        let mut n: Vec<String> = names.iter().map(|s| s.to_ascii_lowercase()).collect();
        n.sort();
        n
    };
    norm(a) == norm(b)
}

/// The table of `static_entries` and every slot's certificate, slot `replace.0` taking
/// `replace.1` instead of its own.
fn table(
    static_entries: &[CertEntry],
    slots: &[Slot],
    replace: Option<(usize, &StoredCert)>,
) -> Result<CertTable, AcmeError> {
    let mut entries = static_entries.to_vec();
    for (index, slot) in slots.iter().enumerate() {
        let cert = match replace {
            Some((i, cert)) if i == index => Some(cert),
            _ => slot.cert.as_ref(),
        };
        entries.extend(cert.map(StoredCert::entry));
    }
    Ok(CertTable::from_entries(&entries)?)
}

async fn run(shared: &Shared) {
    let mut account: Option<Account> = None;
    loop {
        let now = now_ms();
        let due: Vec<usize> = {
            let state = lock(&shared.state);
            (0..state.slots.len())
                .filter(|&i| state.slots[i].due_ms() <= now)
                .collect()
        };
        for index in due {
            attempt(shared, index, &mut account).await;
        }
        let next = {
            let state = lock(&shared.state);
            state.slots.iter().map(Slot::due_ms).min()
        };
        let wait = next.map_or(MAX_SLEEP, |at| {
            Duration::from_millis(u64::try_from(at - now_ms()).unwrap_or(0))
        });
        let wait = wait.clamp(MIN_SLEEP, MAX_SLEEP);
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            () = shared.wake.notified() => {}
        }
    }
}

/// One order for slot `index`: installed on success, backed off on failure.
async fn attempt(shared: &Shared, index: usize, account: &mut Option<Account>) {
    let names = lock(&shared.state).slots[index].names.clone();
    log_order(&names);
    let issued = order(shared, &names, account).await;
    let result = issued.and_then(|cert| install(shared, index, cert));
    let mut state = lock(&shared.state);
    let slot = &mut state.slots[index];
    match result {
        Ok(()) => installed(slot),
        Err(err) => {
            // A CA that failed may have moved or restarted: fetch its directory again next time.
            *account = None;
            failed(shared, slot, &err);
        }
    }
}

fn log_order(names: &[String]) {
    tracing::info!(?names, "ordering a certificate");
}

fn installed(slot: &mut Slot) {
    tracing::info!(names = ?slot.names, "certificate installed");
    slot.failures = 0;
    slot.not_before_ms = 0;
    slot.forced = false;
    slot.last_error = None;
    slot.issued += 1;
}

fn failed(shared: &Shared, slot: &mut Slot, err: &AcmeError) {
    tracing::warn!(names = ?slot.names, error = %err, "certificate order failed");
    slot.failures += 1;
    slot.last_error = Some(err.to_string());
    slot.not_before_ms = now_ms().saturating_add(backoff_ms(&shared.config, slot.failures));
}

async fn order(
    shared: &Shared,
    names: &[String],
    account: &mut Option<Account>,
) -> Result<StoredCert, AcmeError> {
    let account = match account {
        Some(account) => account,
        None => account.insert(client::account(&shared.config, &shared.store).await?),
    };
    client::issue(
        account,
        names,
        shared.config.challenge,
        &shared.challenges,
        shared.config.order_timeout,
    )
    .await
}

/// Checks `cert` in a new table, writes it to the store (fsynced), then swaps the table in.
fn install(shared: &Shared, index: usize, cert: StoredCert) -> Result<(), AcmeError> {
    let window = leaf_window(&cert)?;
    let mut state = lock(&shared.state);
    let table = table(&state.static_entries, &state.slots, Some((index, &cert)))?;
    shared.store.save(&cert)?;
    shared.certs.replace(table);
    let slot = &mut state.slots[index];
    slot.window = Some(window);
    slot.cert = Some(cert);
    Ok(())
}

/// `retry_initial` doubled per failure after the first, capped at `retry_max`.
fn backoff_ms(config: &AcmeConfig, failures: u32) -> i64 {
    let initial = config.retry_initial.as_millis();
    let doubled = initial.saturating_mul(1u128 << failures.saturating_sub(1).min(32));
    let capped = doubled.min(config.retry_max.as_millis());
    i64::try_from(capped).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_up_to_the_cap() {
        let mut config = AcmeConfig::new("https://ca.test/dir", "/tmp/x", vec![]);
        config.retry_initial = Duration::from_secs(1);
        config.retry_max = Duration::from_secs(10);
        let waits: Vec<i64> = (1..=6).map(|f| backoff_ms(&config, f)).collect();
        assert_eq!(waits, [1000, 2000, 4000, 8000, 10_000, 10_000]);
        assert_eq!(backoff_ms(&config, 200), 10_000);
    }

    #[test]
    fn renewal_is_due_two_thirds_into_the_lifetime() {
        let mut slot = slot(vec!["a.test".to_owned()], &[]);
        assert_eq!(slot.due_ms(), 0, "a missing certificate is due now");
        slot.cert = Some(StoredCert {
            names: slot.names.clone(),
            chain_pem: String::new(),
            key_pem: String::new(),
        });
        slot.window = Some((0, 90 * 86_400));
        assert_eq!(slot.renew_at(), Some(60 * 86_400));
        assert_eq!(slot.due_ms(), 60 * 86_400 * 1000);
        slot.not_before_ms = 61 * 86_400 * 1000;
        assert_eq!(slot.due_ms(), 61 * 86_400 * 1000, "a backoff delays it");
        slot.forced = true;
        slot.not_before_ms = 0;
        assert_eq!(slot.due_ms(), 0, "a forced renewal is due now");
    }
}
