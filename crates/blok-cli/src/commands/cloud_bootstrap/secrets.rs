//! The two secrets an install cannot start without: `root-key` (seals every value it stores) and the
//! secret its sessions are signed with. Both live in the control-plane folder's
//! `.blok/connections.secret.json`, and the instance on the host gets the same ones.

use std::collections::BTreeMap;
use std::path::Path;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use blok_domain::BlokError;
use ring::rand::{SecureRandom as _, SystemRandom};
use serde_json::json;

use crate::commands::cloud_api::cloud_error;
use crate::project::{ConnectionSecretsFile, StoredConnection};

fn random_bytes() -> Result<[u8; 32], BlokError> {
    let mut bytes = [0_u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| cloud_error("the system gave no random bytes"))?;
    Ok(bytes)
}

/// 256 random bits, as text safe in a URL or an env file.
pub(super) fn random() -> Result<String, BlokError> {
    Ok(URL_SAFE_NO_PAD.encode(random_bytes()?))
}

/// The install's connections and session secret; [`Self::made`] names the ones made here.
pub struct Secrets {
    file: ConnectionSecretsFile,
    jwt: String,
    made: Vec<&'static str>,
}

// Never prints a value.
impl std::fmt::Debug for Secrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Secrets")
            .field("made", &self.made)
            .finish_non_exhaustive()
    }
}

impl Secrets {
    /// The folder's secrets, with a `root-key` and a `jwt` made in memory when it has none.
    pub fn load_or_make(control_plane: &Path) -> Result<Self, BlokError> {
        let file = ConnectionSecretsFile::load_or_default(control_plane)?;
        Self::complete(file, std::env::var("BLOK_JWT_SECRET").ok())
    }

    fn complete(
        mut file: ConnectionSecretsFile,
        jwt_env: Option<String>,
    ) -> Result<Self, BlokError> {
        let mut made = Vec::new();
        if field(&file, "root-key", "key").is_none() {
            // The form lib/seal.ts reads: 32 bytes in plain base64.
            set(
                &mut file,
                "root-key",
                "key",
                STANDARD.encode(random_bytes()?),
            );
            made.push("root-key");
        }
        let known = jwt_env
            .filter(|v| !v.is_empty())
            .or_else(|| field(&file, "jwt", "secret"));
        let jwt = if let Some(secret) = known {
            secret
        } else {
            let secret = random()?;
            set(&mut file, "jwt", "secret", secret.clone());
            made.push("jwt");
            secret
        };
        Ok(Self { file, jwt, made })
    }

    /// The environment `blokctl serve` reads them from.
    pub fn env(&self) -> [(&'static str, String); 2] {
        let connections: BTreeMap<_, _> = self
            .file
            .connections
            .iter()
            .map(|(alias, connection)| (alias, &connection.fields))
            .collect();
        [
            ("BLOK_JWT_SECRET", self.jwt.clone()),
            ("BLOK_CONNECTIONS_JSON", json!(connections).to_string()),
        ]
    }

    /// Writes what was made to the folder. Only a new install takes new secrets: on a database in
    /// use, another `root-key` could read nothing it holds.
    pub fn keep(&self, control_plane: &Path, first_run: bool) -> Result<(), BlokError> {
        if self.made.is_empty() {
            return Ok(());
        }
        let made = self.made.join(" and ");
        if !first_run {
            return Err(cloud_error(format!(
                "this database already holds an install, and the control-plane folder has no {made}"
            ))
            .with_remediation(
                "restore that install's .blok/connections.secret.json (or set BLOK_JWT_SECRET, for `jwt` alone)",
            ));
        }
        let path = self.file.save(control_plane)?;
        eprintln!(
            "Made the install's {made} in {}: back it up. Without `root-key` nothing the install stores sealed can be read again.",
            path.display()
        );
        Ok(())
    }
}

fn field(file: &ConnectionSecretsFile, alias: &str, name: &str) -> Option<String> {
    let value = file.connections.get(alias)?.fields.get(name)?;
    Some(value.clone()).filter(|v| !v.is_empty())
}

fn set(file: &mut ConnectionSecretsFile, alias: &str, name: &str, value: String) {
    let connection = StoredConnection {
        provider: alias.to_owned(),
        fields: BTreeMap::from([(name.to_owned(), value)]),
    };
    file.connections.insert(alias.to_owned(), connection);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::cloud_hosts::tests::scratch;

    #[test]
    fn a_new_install_gets_its_secrets_once() -> Result<(), Box<dyn std::error::Error>> {
        let dir = scratch("bootstrap-secrets")?;
        let first = Secrets::complete(ConnectionSecretsFile::default(), None)?;
        assert_eq!(first.made, ["root-key", "jwt"]);
        first.keep(&dir, true)?;
        let again = Secrets::complete(ConnectionSecretsFile::load_or_default(&dir)?, None)?;
        assert_eq!(again.made, [""; 0]);
        assert_eq!(again.env(), first.env());
        let key = field(&again.file, "root-key", "key").unwrap_or_default();
        assert_eq!(STANDARD.decode(key)?.len(), 32);
        assert!(!format!("{again:?}").contains(&again.jwt));
        Ok(())
    }

    #[test]
    fn an_install_in_use_never_gets_a_new_root_key() -> Result<(), Box<dyn std::error::Error>> {
        let dir = scratch("bootstrap-secrets-used")?;
        let secrets = Secrets::complete(ConnectionSecretsFile::default(), Some("s".into()))?;
        assert_eq!(secrets.made, ["root-key"]);
        assert!(secrets.keep(&dir, false).is_err());
        assert!(!dir.join(".blok/connections.secret.json").exists());
        Ok(())
    }
}
