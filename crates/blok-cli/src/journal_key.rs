//! The key the run journal is sealed under (CORE-11): `BLOK_JOURNAL_KEY`, 32 bytes in base64,
//! and `BLOK_JOURNAL_PREVIOUS_KEYS`, retired ones that still open what they sealed.

use blok_domain::BlokError;
use blok_store_sql::{JournalSeal, SqlStore};

const KEY: &str = "BLOK_JOURNAL_KEY";
const PREVIOUS: &str = "BLOK_JOURNAL_PREVIOUS_KEYS";

/// `store` with its journal sealed, when the environment holds a key.
pub(crate) async fn sealed(store: SqlStore) -> Result<SqlStore, BlokError> {
    let seal = from_env(&|name| std::env::var(name).ok())?;
    store.with_journal_seal(seal).await
}

/// Whether the environment holds a key for the journal.
pub(crate) fn is_set() -> bool {
    std::env::var(KEY).is_ok_and(|value| !value.trim().is_empty())
}

fn from_env(env: &dyn Fn(&str) -> Option<String>) -> Result<Option<JournalSeal>, BlokError> {
    let set = |name: &str| env(name).filter(|value| !value.trim().is_empty());
    let previous = set(PREVIOUS).unwrap_or_default();
    let mut previous = previous.split(',').map(str::trim).filter(|k| !k.is_empty());
    match set(KEY) {
        Some(current) => JournalSeal::new(&current, previous).map(Some),
        None if previous.next().is_some() => Err(BlokError::invalid_input(
            format!("{PREVIOUS} needs {KEY}: the current key seals, the previous ones only open."),
            "cli.serve",
        )),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_comes_from_the_environment() {
        const ONE: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
        let read = |key: &str, previous: &str| {
            let (key, previous) = (key.to_owned(), previous.to_owned());
            from_env(&move |name| {
                Some(if name == KEY {
                    key.clone()
                } else {
                    previous.clone()
                })
            })
            .map(|seal| seal.is_some())
            .map_err(|e| e.code)
        };
        assert_eq!(read("", " "), Ok(false));
        assert_eq!(read(ONE, &format!("{ONE}, ,{ONE}")), Ok(true));
        assert!(read("", ONE).is_err(), "a previous key alone seals nothing");
        assert!(read("too-short", "").is_err());
    }
}
