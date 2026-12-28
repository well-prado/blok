//! The account of the person's own AI model. It is theirs, not a project's. Under `blokctl dev` it
//! stays in their home folder, where no node, deploy or commit takes it; elsewhere their browser has
//! it (`seal.rs`).

use std::io::Write as _;
use std::net::IpAddr;
use std::path::PathBuf;

use blok_domain::{BlokError, ErrorCategory};
use blok_server::studio_api::ask::Account;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::refused;
use crate::project::cli_io;

const FILE: &str = ".blok/studio-ai.json";
/// What a Claude account is asked with unless the person names another.
const CLAUDE: &str = "claude-opus-5-6";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Provider {
    Anthropic,
    /// `OpenAI`, and whoever speaks its Chat Completions: Ollama, `OpenRouter`, a company's own.
    OpenAi,
}

impl Provider {
    const fn base(self) -> &'static str {
        match self {
            Self::Anthropic => "https://api.anthropic.com",
            Self::OpenAi => "https://api.openai.com/v1",
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Kept {
    pub provider: Provider,
    pub api_key: String,
    pub model: String,
    /// `None`: the provider's own address.
    pub api_base: Option<String>,
}

impl Kept {
    pub(super) fn base(&self) -> &str {
        self.api_base
            .as_deref()
            .unwrap_or_else(|| self.provider.base())
    }

    /// What the page sees of it.
    pub(super) fn shown(&self) -> Value {
        json!({
            "set": true, "provider": self.provider, "model": self.model, "apiBase": self.api_base,
        })
    }
}

pub(super) struct Accounts {
    file: Option<PathBuf>,
}

impl Accounts {
    pub(super) fn new(home: Option<PathBuf>) -> Self {
        Self {
            file: home.map(|home| home.join(FILE)),
        }
    }

    pub(super) fn read(&self) -> Option<Kept> {
        let text = std::fs::read_to_string(self.file.as_ref()?).ok()?;
        serde_json::from_str(&text).ok()
    }

    pub(super) fn show(&self) -> Value {
        self.read()
            .map_or_else(|| json!({ "set": false }), |kept| kept.shown())
    }

    pub(super) fn keep(&self, asked: &Account) -> Result<Value, BlokError> {
        let made = made_of(asked, self.read())?;
        let file = self.file.as_ref().ok_or_else(|| {
            let why = "There is no home folder to keep the key in.";
            BlokError::new("no_home", why, super::NODE, ErrorCategory::Configuration)
        })?;
        let text = serde_json::to_string(&made)
            .map_err(|e| BlokError::unexpected(e.to_string(), super::NODE))?;
        write_private(file, &text).map_err(|e| cli_io("keep the AI key", &e))?;
        Ok(made.shown())
    }

    pub(super) fn forget(&self) -> Result<Value, BlokError> {
        match self.file.as_ref().map(std::fs::remove_file) {
            Some(Err(e)) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(cli_io("forget the AI key", &e))
            }
            _ => Ok(json!({ "set": false })),
        }
    }
}

/// Nobody else of the machine reads it, not even while it is written.
fn write_private(file: &std::path::Path, text: &str) -> std::io::Result<()> {
    let folder = file.parent().unwrap_or(file);
    std::fs::create_dir_all(folder)?;
    let fresh = file.with_extension(format!("{}.new", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut out = options.open(&fresh)?;
    out.write_all(text.as_bytes())?;
    out.sync_all()?;
    std::fs::rename(&fresh, file)
}

pub(super) fn made_of(asked: &Account, before: Option<Kept>) -> Result<Kept, BlokError> {
    let provider = match asked.provider.as_str() {
        "anthropic" => Provider::Anthropic,
        "openai" => Provider::OpenAi,
        _ => return Err(bad("The provider is anthropic or openai.")),
    };
    let given = |text: &Option<String>| {
        let text = text.as_deref().map(str::trim).unwrap_or_default();
        (!text.is_empty()).then(|| text.to_owned())
    };
    let api_base = given(&asked.api_base)
        .map(|base| address(&base))
        .transpose()?;
    let api_base = api_base.filter(|base| base != provider.base());
    // A key goes only to who it was given for.
    let before = before.filter(|old| old.provider == provider && old.api_base == api_base);
    let is_here = api_base
        .as_deref()
        .is_some_and(|base| base.starts_with("http://"));
    let api_key = given(&asked.api_key).or_else(|| before.map(|old| old.api_key));
    let api_key = match api_key {
        Some(key) if key.chars().all(|c| c.is_ascii_graphic()) => key,
        Some(_) => return Err(bad("The key has a space or a sign no key has.")),
        None if is_here => String::new(),
        None => return Err(bad("Give the key of your account.")),
    };
    let model = match (given(&asked.model), provider) {
        (Some(model), _) if model.len() <= 200 && !model.contains(char::is_whitespace) => model,
        (None, Provider::Anthropic) => CLAUDE.to_owned(),
        _ => return Err(bad("Name the model, as your provider writes it.")),
    };
    Ok(Kept {
        provider,
        api_key,
        model,
        api_base,
    })
}

/// An address the key may go to: `https`, or this machine.
fn address(text: &str) -> Result<String, BlokError> {
    let url = reqwest::Url::parse(text).map_err(|_| bad("The address is not one."))?;
    let host = url.host_str().unwrap_or_default();
    let ip = host.trim_matches(['[', ']']).parse::<IpAddr>();
    let is_here = host == "localhost" || ip.is_ok_and(|ip| ip.is_loopback());
    let is_plain = url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none();
    let is_safe = url.scheme() == "https" || (url.scheme() == "http" && is_here);
    if !is_plain || !is_safe || host.is_empty() {
        let why = "The address starts with https://, or is of this machine, and has no ? or #.";
        return Err(bad(why));
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

pub(super) fn bad(why: &str) -> BlokError {
    refused("invalid_ai_account", why)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn asked(provider: &str, key: &str, base: &str, model: &str) -> Account {
        let some = |text: &str| (!text.is_empty()).then(|| text.to_owned());
        Account {
            provider: provider.to_owned(),
            api_key: some(key),
            model: some(model),
            api_base: some(base),
        }
    }

    #[test]
    fn a_key_goes_only_to_who_it_was_given_for() {
        let first = made_of(&asked("anthropic", "sk-1", "", ""), None).unwrap();
        assert_eq!(first.base(), "https://api.anthropic.com");
        let again = asked("anthropic", "", "", "another-model");
        let again = made_of(&again, Some(first.clone())).unwrap();
        assert_eq!((&*again.api_key, &*again.model), ("sk-1", "another-model"));
        let elsewhere = asked("anthropic", "", "https://other.example", "");
        assert!(made_of(&elsewhere, Some(first.clone())).is_err());
        let other = asked("openai", "", "", "m");
        assert!(made_of(&other, Some(first)).is_err());
    }

    #[test]
    fn an_address_is_safe_or_of_this_machine() {
        for good in [
            "https://ai.example/v1/",
            "http://localhost:11434/v1",
            "http://[::1]:1/v1",
        ] {
            assert!(address(good).is_ok(), "{good}");
        }
        let refused = [
            "http://ai.example/v1",
            "https://me:pw@ai.example",
            "https://ai.example/v1?key=1",
            "file:///etc/passwd",
            "ai.example",
        ];
        for bad in refused {
            assert!(address(bad).is_err(), "{bad}");
        }
        // A model of this machine asks for no key.
        assert!(made_of(&asked("openai", "", "http://127.0.0.1:11434/v1", "m"), None).is_ok());
        assert!(made_of(&asked("openai", "", "https://ai.example/v1", "m"), None).is_err());
        assert!(made_of(&asked("openai", "sk", "", ""), None).is_err());
    }
}
