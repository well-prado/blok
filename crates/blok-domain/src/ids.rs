//! Validated domain identifier newtypes ("Make Illegal States Unrepresentable").

use std::fmt;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::error::BlokError;

static UNIT_ID_RE: LazyLock<Regex> = LazyLock::new(|| {
    #[allow(clippy::expect_used)]
    Regex::new(r"^[a-z][a-z0-9-]*(/[a-z][a-z0-9-]*)+@[1-9][0-9]*$")
        .expect("static unit id regex is valid")
});

static STEP_NAME_RE: LazyLock<Regex> = LazyLock::new(|| {
    #[allow(clippy::expect_used)]
    Regex::new(r"^[A-Za-z0-9_-]+$").expect("static step name regex is valid")
});

static ERROR_CODE_RE: LazyLock<Regex> = LazyLock::new(|| {
    #[allow(clippy::expect_used)]
    Regex::new(r"^[a-z][a-z0-9_]*$").expect("static error code regex is valid")
});

static SHA256_DIGEST_RE: LazyLock<Regex> = LazyLock::new(|| {
    #[allow(clippy::expect_used)]
    Regex::new(r"^sha256:[a-f0-9]{64}$").expect("static sha256 regex is valid")
});

/// Reserved root names in workflow scope that cannot be used as step names.
pub const RESERVED_STEP_NAMES: &[&str] = &["request", "env", "prev", "item", "error", "auth"];

/// Canonical node or workflow identifier: `<module>/<name>@<version>`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct UnitId(String);

impl UnitId {
    /// Parses and validates a canonical `<module>/<name>@<version>` identifier.
    pub fn parse(raw: impl Into<String>) -> Result<Self, BlokError> {
        let value = raw.into();
        if !UNIT_ID_RE.is_match(&value) {
            return Err(BlokError::validation(
                "invalid_unit_id",
                format!("Bad unit id \"{value}\". Expected \"<module>/<node>@<version>\"."),
                &value,
            ));
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for UnitId {
    type Error = BlokError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(value)
    }
}

impl From<UnitId> for String {
    fn from(value: UnitId) -> Self {
        value.0
    }
}

impl fmt::Display for UnitId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Validated workflow step name (non-reserved identifier).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct StepName(String);

impl StepName {
    pub fn parse(raw: impl Into<String>) -> Result<Self, BlokError> {
        let value = raw.into();
        if !STEP_NAME_RE.is_match(&value) || RESERVED_STEP_NAMES.contains(&value.as_str()) {
            return Err(BlokError::validation(
                "invalid_step_name",
                format!("\"{value}\" cannot be a step name."),
                "workflow",
            ));
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for StepName {
    type Error = BlokError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(value)
    }
}

impl From<StepName> for String {
    fn from(value: StepName) -> Self {
        value.0
    }
}

impl fmt::Display for StepName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Validated lower-snake-case business error code (e.g. `card_declined`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ErrorCode(String);

impl ErrorCode {
    pub fn parse(raw: impl Into<String>) -> Result<Self, BlokError> {
        let value = raw.into();
        if !ERROR_CODE_RE.is_match(&value) {
            return Err(BlokError::validation(
                "invalid_error_code",
                format!(
                    "\"{value}\" cannot be an error code. Use lower case and underscores, such as cart_is_empty."
                ),
                "workflow",
            ));
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ErrorCode {
    type Error = BlokError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(value)
    }
}

impl From<ErrorCode> for String {
    fn from(value: ErrorCode) -> Self {
        value.0
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Validated lowercase SHA-256 content digest (`sha256:<64 hex chars>`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Sha256Digest(String);

impl Sha256Digest {
    pub fn parse(raw: impl Into<String>) -> Result<Self, BlokError> {
        let value = raw.into();
        if !SHA256_DIGEST_RE.is_match(&value) {
            return Err(BlokError::validation(
                "invalid_digest",
                format!("Invalid sha256 digest \"{value}\"."),
                "manifest",
            ));
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Constructs a valid lowercase `sha256:<64-hex>` digest directly from 32 raw hash bytes.
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        use std::fmt::Write as _;
        let mut hex = String::with_capacity(71);
        hex.push_str("sha256:");
        for b in bytes {
            let _ = write!(&mut hex, "{b:02x}");
        }
        Self(hex)
    }
}

impl TryFrom<String> for Sha256Digest {
    type Error = BlokError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(value)
    }
}

impl From<Sha256Digest> for String {
    fn from(value: Sha256Digest) -> Self {
        value.0
    }
}

impl fmt::Display for Sha256Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
