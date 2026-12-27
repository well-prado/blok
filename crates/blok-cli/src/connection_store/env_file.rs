//! `.blok/connections.secret.json` under `blokctl dev` (BLOK-447): read again when it changes, so
//! a value written by the Studio or by `blokctl connection add` reaches the next step, and
//! written by the Studio's Connections screen.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError, RwLock};
use std::time::SystemTime;

use blok_domain::BlokError;
use blok_engine::{MemorySecretStore, SecretStore, connection_key};
use blok_server::studio_api::v1::connections::NewValue;

use super::db::{bad, validate_name};
use crate::commands::engine_loader::{load_secret_store, merge_connection_env};
use crate::project::{ConnectionSecretsFile, StoredConnection};

type Stamp = Option<(SystemTime, u64)>;

pub(crate) struct EnvFile {
    project_dir: PathBuf,
    jwt_secret: Option<String>,
    held: RwLock<(Stamp, MemorySecretStore)>,
    /// One writer of the file at a time.
    writing: Mutex<()>,
}

impl EnvFile {
    pub(crate) fn new(
        project_dir: &Path,
        jwt_secret: Option<&str>,
        store: MemorySecretStore,
    ) -> Self {
        Self {
            project_dir: project_dir.to_path_buf(),
            jwt_secret: jwt_secret.map(str::to_owned),
            // No stamp: the first read looks at the file again.
            held: RwLock::new((None, store)),
            writing: Mutex::new(()),
        }
    }

    fn stamp(&self) -> Stamp {
        let path = self.project_dir.join(".blok/connections.secret.json");
        let meta = std::fs::metadata(path).ok()?;
        Some((meta.modified().ok()?, meta.len()))
    }

    /// Everything the environment and the file hold now. A file that does not read keeps what was
    /// held: somebody is half way through an edit.
    pub(crate) fn now(&self) -> MemorySecretStore {
        let stamp = self.stamp();
        {
            let held = self.held.read().unwrap_or_else(PoisonError::into_inner);
            if held.0 == stamp {
                return held.1.clone();
            }
        }
        let read = load_secret_store(&self.project_dir, self.jwt_secret.as_deref());
        let mut held = self.held.write().unwrap_or_else(PoisonError::into_inner);
        match read {
            Ok(store) => held.1 = store,
            Err(err) => eprintln!(
                "blok: the connections keep their last values: {}",
                err.message
            ),
        }
        held.0 = stamp;
        held.1.clone()
    }

    /// Refuses to touch what the environment sets: it wins over the file, so nothing would change.
    fn in_the_file(name: &str) -> Result<(), BlokError> {
        let mut environment = MemorySecretStore::new();
        merge_connection_env(&mut environment)?;
        if environment.resolve_connection(name).is_none() {
            return Ok(());
        }
        let why = format!(
            "The environment sets connection \"{name}\" (BLOK_CONN_* or BLOK_CONNECTIONS_JSON), and it wins over the project's file. Change it there."
        );
        Err(bad("conflict", why))
    }

    fn edit<T>(
        &self,
        name: &str,
        change: impl FnOnce(&mut BTreeMap<String, StoredConnection>, String) -> Result<T, BlokError>,
    ) -> Result<T, BlokError> {
        Self::in_the_file(name)?;
        let _alone = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        let mut file = ConnectionSecretsFile::load_or_default(&self.project_dir)?;
        let key = connection_key(name);
        let mut known = file.connections.keys();
        let known = known.find(|known| connection_key(known) == key).cloned();
        let done = change(
            &mut file.connections,
            known.unwrap_or_else(|| name.to_owned()),
        )?;
        file.save(&self.project_dir)?;
        // Two writes in one tick of the file system's clock may leave the same stamp.
        self.held.write().unwrap_or_else(PoisonError::into_inner).0 = None;
        Ok(done)
    }

    pub(crate) fn write(&self, name: &str, value: &NewValue) -> Result<(), BlokError> {
        validate_name(name)?;
        self.edit(name, |connections, name| {
            let before = connections.remove(&name);
            let (was, held) =
                before.map_or_else(Default::default, |b| (Some(b.provider), b.fields));
            let fields = value.over(&held)?;
            let provider = value
                .provider
                .clone()
                .or(was)
                .unwrap_or_else(|| name.clone());
            connections.insert(name, StoredConnection { provider, fields });
            Ok(())
        })
    }

    pub(crate) fn remove(&self, name: &str) -> Result<(), BlokError> {
        self.edit(name, |connections, name| {
            let gone = connections.remove(&name);
            let missing = || {
                bad(
                    "not_found",
                    format!("The app has no connection \"{name}\"."),
                )
            };
            gone.map(|_| ()).ok_or_else(missing)
        })
    }
}

impl SecretStore for EnvFile {
    fn resolve_connection(&self, name: &str) -> Option<BTreeMap<String, String>> {
        self.now().resolve_connection(name)
    }
}
