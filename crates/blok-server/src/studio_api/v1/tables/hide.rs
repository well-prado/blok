//! What nobody sees of a table, whatever their key: passwords, tokens and what they are made from.

use std::collections::BTreeSet;

use blok_engine::redact::{REDACTED, Redactor};
use blok_engine::table_look::{AppTable, ColumnKind, JSON_MOST, TableColumn};
use serde_json::Value;

/// A column with one of these anywhere in its name keeps a secret, or something one is found by.
/// The names a project hides (blok.json `redact`) and BLOK's own come on top.
const SECRET_WORDS: &[&str] = &[
    "passw",
    "pwd",
    "senha",
    "secret",
    "segredo",
    "token",
    "hash",
    "salt",
    "apikey",
    "privatekey",
    "credential",
    "verifier",
    "challenge",
    "nonce",
    "totp",
    "sessionid",
    "cvv",
];
/// A word that holds one of those and is no secret: `secretaria_id`.
const NOT_SECRET: &str = "secretar";

pub(super) struct Hidden {
    redactor: Redactor,
    /// Table and column.
    columns: BTreeSet<(String, String)>,
}

/// A value as it may be shown.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Cell {
    pub text: Option<String>,
    /// It goes on.
    pub cut: bool,
    /// There is one, and it was kept back.
    pub hidden: bool,
}

impl Hidden {
    pub(super) fn of(tables: &[AppTable], redactor: &Redactor) -> Self {
        let mut hidden = Self {
            redactor: redactor.clone(),
            columns: BTreeSet::new(),
        };
        let place =
            |table: &AppTable, column: &TableColumn| (table.name.clone(), column.name.clone());
        let secret = tables.iter().flat_map(|table| {
            let columns = table.columns.iter();
            let secret = columns.filter(|column| hidden.names_a_secret(&column.name, column.kind));
            secret.map(move |column| place(table, column))
        });
        hidden.columns = secret.collect();
        // A key to a hidden column holds the same value, whatever its own name says.
        loop {
            let points = |column: &TableColumn| {
                let to = column.points_to.as_ref();
                to.is_some_and(|to| hidden.columns.contains(to))
            };
            let columns = tables.iter().flat_map(|table| {
                let columns = table.columns.iter().filter(|column| points(column));
                columns.map(move |column| place(table, column))
            });
            let more: Vec<_> = columns.filter(|at| !hidden.columns.contains(at)).collect();
            if more.is_empty() {
                return hidden;
            }
            hidden.columns.extend(more);
        }
    }

    pub(super) fn hides(&self, table: &str, column: &str) -> bool {
        let at = (table.to_owned(), column.to_owned());
        self.columns.contains(&at)
    }

    /// `max_tokens` and `has_password` are no secret: what they hold is a number or a yes.
    fn names_a_secret(&self, name: &str, kind: ColumnKind) -> bool {
        let plain = matches!(
            kind,
            ColumnKind::Number | ColumnKind::Bool | ColumnKind::Time
        );
        !plain && self.is_secret(name)
    }

    fn is_secret(&self, name: &str) -> bool {
        let letters = name.chars().filter(|c| c.is_alphanumeric());
        let word: String = letters.flat_map(char::to_lowercase).collect();
        let word = word.replace(NOT_SECRET, "");
        self.redactor.hides(name) || SECRET_WORDS.iter().any(|secret| word.contains(secret))
    }

    /// `value` in up to `most` characters. One that is JSON loses the secrets inside it, and one
    /// too long to be read as JSON is kept back: nobody knows what is in it.
    pub(super) fn cell(&self, value: Option<String>, most: u32) -> Cell {
        let Some(mut text) = value else {
            return Cell::default();
        };
        if text.trim_start().starts_with(['{', '[']) {
            if let Ok(mut value) = serde_json::from_str::<Value>(&text) {
                if self.strip(&mut value) {
                    text = value.to_string();
                }
            } else if text.chars().count() > to_usize(JSON_MOST) {
                return Cell {
                    hidden: true,
                    ..Cell::default()
                };
            }
        }
        let end = text.char_indices().nth(to_usize(most)).map(|(at, _)| at);
        if let Some(end) = end {
            text.truncate(end);
        }
        Cell {
            text: Some(text),
            cut: end.is_some(),
            hidden: false,
        }
    }

    /// Takes every secret out, and says whether there was one.
    fn strip(&self, value: &mut Value) -> bool {
        match value {
            Value::Object(map) => map.iter_mut().fold(false, |found, (key, inner)| {
                let plain = matches!(inner, Value::Null | Value::Bool(_) | Value::Number(_));
                if self.redactor.hides(key) && !inner.is_null() || !plain && self.is_secret(key) {
                    *inner = Value::from(REDACTED);
                    return true;
                }
                self.strip(inner) || found
            }),
            Value::Array(items) => {
                // Every one of them, also after the first that had a secret.
                let mut found = false;
                for item in items {
                    found |= self.strip(item);
                }
                found
            }
            _ => false,
        }
    }
}

fn to_usize(n: u32) -> usize {
    usize::try_from(n).unwrap_or(usize::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn column(name: &str, kind: ColumnKind, to: Option<(&str, &str)>) -> TableColumn {
        TableColumn {
            name: name.to_owned(),
            declared: String::new(),
            kind,
            nullable: true,
            key: false,
            points_to: to.map(|(table, column)| (table.to_owned(), column.to_owned())),
        }
    }

    fn table(name: &str, columns: Vec<TableColumn>) -> AppTable {
        AppTable {
            name: name.to_owned(),
            columns,
            guess: None,
        }
    }

    fn hidden(names: &[(&str, ColumnKind)]) -> Vec<String> {
        let columns = names.iter().map(|(name, kind)| column(name, *kind, None));
        let table = table("t", columns.collect());
        let hidden = Hidden::of(std::slice::from_ref(&table), &Redactor::new(["cpf"]));
        let names = names.iter().map(|(name, _)| (*name).to_owned());
        names.filter(|name| hidden.hides("t", name)).collect()
    }

    #[test]
    fn a_column_that_keeps_a_secret_is_hidden_by_any_name() {
        let secret = [
            "password_hash",
            "senha",
            "SenhaAntiga",
            "pix_token",
            "token_hash",
            "code_verifier",
            "api_key",
            "client_secret_sealed",
            "cpf",
        ];
        let all: Vec<_> = secret.iter().map(|n| (*n, ColumnKind::Text)).collect();
        assert_eq!(hidden(&all), secret);
    }

    #[test]
    fn a_column_that_only_sounds_like_one_is_shown() {
        let shown = [
            ("name", ColumnKind::Text),
            ("secretaria_id", ColumnKind::Text),
            ("tokens_in", ColumnKind::Number),
            ("has_password", ColumnKind::Bool),
            ("password_changed_at", ColumnKind::Time),
        ];
        assert_eq!(hidden(&shown), Vec::<String>::new());
    }

    #[test]
    fn a_key_to_a_hidden_column_is_hidden_too() {
        let sessions = table("sessions", vec![column("token", ColumnKind::Text, None)]);
        let to = Some(("sessions", "token"));
        let visits = table("visits", vec![column("session", ColumnKind::Text, to)]);
        let to = Some(("visits", "session"));
        let clicks = table("clicks", vec![column("visit", ColumnKind::Text, to)]);
        let hidden = Hidden::of(&[clicks, visits, sessions], &Redactor::default());
        assert!(hidden.hides("visits", "session") && hidden.hides("clicks", "visit"));
    }

    #[test]
    fn json_loses_its_secrets_and_one_too_long_to_read_is_kept_back() {
        let hidden = Hidden::of(&[], &Redactor::default());
        let json = r#"{"user":"ana","auth":[{"password_hash":"x1"}],"max_tokens":3}"#;
        let text = hidden
            .cell(Some(json.to_owned()), 500)
            .text
            .unwrap_or_default();
        assert!(
            !text.contains("x1") && text.contains("ana") && text.contains('3'),
            "{text}"
        );

        let long = format!("{{\"password\":\"x1\",\"a\":\"{}", "b".repeat(70_000));
        let cell = hidden.cell(Some(long), 100);
        assert_eq!((cell.text, cell.hidden), (None, true));

        // It starts as JSON does and is none.
        let cell = hidden.cell(Some("[urgente] ligar".to_owned()), 9);
        assert_eq!((cell.text.as_deref(), cell.cut), (Some("[urgente]"), true));
    }
}
