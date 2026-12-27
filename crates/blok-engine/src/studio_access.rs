//! Who may open Studio on a server, and what each one did there (BLOK-454): keys with their
//! permissions, the browser sessions made from them, and the record of actions.
//!
//! A key is 256 random bits, so its SHA-256 is enough to keep: nobody can guess one from it. The
//! store never sees the key itself.

use std::fmt::Write as _;

use async_trait::async_trait;
use blok_domain::ir::parse_duration_ms;
use blok_domain::{BlokError, ErrorCategory};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// What every key starts with, so a scanner of leaked secrets knows one.
pub const STUDIO_KEY_PREFIX: &str = "blok_studio_";

const NODE: &str = "studio.access";

/// What a key lets its holder do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Permission {
    /// Workflows, runs and queues, without what went through them.
    See,
    /// The data of a run: what each step was given and returned.
    SeeValues,
    /// Try again, stop, signal, pause.
    Operate,
    /// Connections, dashboards and, where they may be written, workflows.
    Edit,
    /// The rows of the app's own tables, which hold its customers (BLOK-452). No other
    /// permission, a key with the first four included, gives it.
    SeeTables,
}

impl Permission {
    pub const ALL: [Self; 5] = [
        Self::See,
        Self::SeeValues,
        Self::Operate,
        Self::Edit,
        Self::SeeTables,
    ];

    /// What a key that manages the others has.
    pub const KEEPER: [Self; 4] = [Self::See, Self::SeeValues, Self::Operate, Self::Edit];

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::See => "see",
            Self::SeeValues => "seeValues",
            Self::Operate => "operate",
            Self::Edit => "edit",
            Self::SeeTables => "seeTables",
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.as_str() == text)
    }
}

/// A key as it is kept and shown: never its secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StudioKey {
    pub id: String,
    /// Whose it is: what the record of actions says.
    pub name: String,
    pub can: Vec<Permission>,
    pub created_at_ms: u64,
    pub created_by: Option<String>,
    /// `None`: until it is cancelled.
    pub expires_at_ms: Option<u64>,
    pub cancelled_at_ms: Option<u64>,
    pub cancelled_by: Option<String>,
    /// To the minute.
    pub last_used_at_ms: Option<u64>,
}

impl StudioKey {
    /// A new key and its secret, which is shown once and kept nowhere.
    pub fn new(
        name: &str,
        can: &[Permission],
        expires_at_ms: Option<u64>,
        created_by: Option<String>,
        now_ms: u64,
    ) -> Result<(Self, String), BlokError> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 80 || name.chars().any(char::is_control) {
            return Err(invalid(
                "Name the key after who uses it, in up to 80 characters.",
            ));
        }
        let mut can = can.to_vec();
        // Whoever acts sees what they act on.
        can.push(Permission::See);
        can.sort_unstable();
        can.dedup();
        if expires_at_ms.is_some_and(|at| at <= now_ms) {
            return Err(invalid("The key would already have expired."));
        }
        let mut id = random_hex()?;
        id.truncate(12);
        let secret = format!("{STUDIO_KEY_PREFIX}{}", random_hex()?);
        let key = Self {
            id: format!("key_{id}"),
            name: name.to_owned(),
            can,
            created_at_ms: now_ms,
            created_by,
            expires_at_ms,
            cancelled_at_ms: None,
            cancelled_by: None,
            last_used_at_ms: None,
        };
        Ok((key, secret))
    }

    #[must_use]
    pub fn opens(&self, now_ms: u64) -> bool {
        self.cancelled_at_ms.is_none() && self.expires_at_ms.is_none_or(|at| now_ms < at)
    }

    #[must_use]
    pub fn may(&self, permission: Permission) -> bool {
        self.can.contains(&permission)
    }
}

/// How long a key lasts when nobody says.
pub const USUAL_LIFE: &str = "90d";

/// When a key made now ends: after `90d` or `12h`, or `None` for `never`.
pub fn ends_at(expires: &str, now_ms: u64) -> Result<Option<u64>, BlokError> {
    if expires == "never" {
        return Ok(None);
    }
    let lasts = parse_duration_ms(expires)
        .map_err(|_| invalid("Say how long the key lasts, such as 90d or 12h, or \"never\"."))?;
    Ok(Some(now_ms.saturating_add(lasts)))
}

/// One action in the record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StudioAct {
    pub id: String,
    pub at_ms: u64,
    /// The key's name, or the subject of a token.
    pub who: String,
    /// `None`: a token with the scope `blok:studio`.
    pub key_id: Option<String>,
    /// The method and the route, such as `POST /__blok/api/runs/:id/cancel`.
    pub action: String,
    /// What it was done to: the path as asked.
    pub target: String,
    /// The answer. `None`: the process ended before it, so nobody knows whether it was done.
    pub status: Option<u16>,
}

/// Which actions to read, the newest first.
#[derive(Debug, Clone, Default)]
pub struct ActSearch {
    pub key_id: Option<String>,
    /// Only the ones before this one, for the next page.
    pub before: Option<(u64, String)>,
    pub limit: u32,
}

/// Where keys, sessions and the record live. Every question goes to the database, so a cancelled
/// key stops on every replica at the next request.
#[async_trait]
pub trait StudioAccess: Send + Sync {
    async fn add_key(&self, key: &StudioKey, secret_hash: &str) -> Result<(), BlokError>;
    async fn keys(&self) -> Result<Vec<StudioKey>, BlokError>;
    /// The key of a secret, whether or not it still opens.
    async fn key_of(&self, secret_hash: &str) -> Result<Option<StudioKey>, BlokError>;
    /// False when there is no such key, or it was cancelled before.
    async fn cancel_key(&self, id: &str, by: Option<&str>, now_ms: u64) -> Result<bool, BlokError>;
    async fn key_used(&self, id: &str, now_ms: u64) -> Result<(), BlokError>;
    async fn add_session(
        &self,
        session_hash: &str,
        key_id: &str,
        (now_ms, until_ms): (u64, u64),
    ) -> Result<(), BlokError>;
    /// The key a session was made from, while the session lasts.
    async fn key_of_session(
        &self,
        session_hash: &str,
        now_ms: u64,
    ) -> Result<Option<StudioKey>, BlokError>;
    async fn end_session(&self, session_hash: &str) -> Result<(), BlokError>;
    /// Failed sign-ins of `caller` in the window that began at `window_ms`.
    async fn failures(&self, caller: &str, window_ms: u64) -> Result<u32, BlokError>;
    async fn add_failure(&self, caller: &str, window_ms: u64) -> Result<(), BlokError>;
    /// Written before the action, so none goes without a trace.
    async fn begin_act(&self, act: &StudioAct) -> Result<(), BlokError>;
    async fn end_act(&self, id: &str, status: u16) -> Result<(), BlokError>;
    async fn acts(&self, search: &ActSearch) -> Result<Vec<StudioAct>, BlokError>;
}

/// What is kept of a key or a session.
#[must_use]
pub fn secret_hash(secret: &str) -> String {
    hex(&Sha256::digest(secret.as_bytes()))
}

/// 256 random bits.
pub fn random_hex() -> Result<String, BlokError> {
    let mut bytes = [0_u8; 32];
    let filled = SystemRandom::new().fill(&mut bytes);
    filled.map_err(|_| BlokError::unexpected("No randomness for a key.", NODE))?;
    Ok(hex(&bytes))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    })
}

fn invalid(why: &str) -> BlokError {
    BlokError::new("invalid_key", why, NODE, ErrorCategory::Validation)
}
