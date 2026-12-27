//! What the project is set to, for Studio's Settings (BLOK-450).

use serde_json::Value;

/// Read at each request: a person may change blok.json in their editor.
pub trait ProjectSettings: Send + Sync {
    /// What `GET /settings` answers, but for the newest BLOK. Never a secret.
    fn read(&self) -> Value;
}
