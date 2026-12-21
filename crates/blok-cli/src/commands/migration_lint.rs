//! `blokctl check`: warns about a destructive migration not applied yet (`DROP TABLE`, `DROP
//! COLUMN`, `RENAME`, a column's type change, `TRUNCATE`). On BLOK Cloud the old release keeps
//! serving while the new one migrates (rollback, canary), so such a change breaks it and can lose
//! data: the safe way is expand/contract. A file says it is meant with `-- blok:allow-destructive`.

use std::path::Path;

use blok_store_sql::{AppMigration, SqlStore};

/// The comment a migration carries to say its destructive statements are meant.
pub const ALLOW_MARKER: &str = "blok:allow-destructive";

/// One warning per destructive statement of a pending migration, in file order.
pub(crate) async fn destructive_warnings(project_dir: &Path) -> Vec<String> {
    let Ok(files) = crate::commands::migrate::load(project_dir) else {
        return Vec::new();
    };
    let applied = applied_in_dev(project_dir).await;
    pending(&files, applied.as_deref())
        .flat_map(|file| {
            findings(&file.sql)
                .into_iter()
                .map(move |what| warning(&file.name, &what))
        })
        .collect()
}

fn warning(file: &str, what: &str) -> String {
    format!(
        "migrations/{file}: {what} breaks the release still serving while this one migrates and \
         can lose data; expand/contract instead (add the new shape, move readers and writers, drop \
         the old one in a later release), or mark the file `-- {ALLOW_MARKER}`"
    )
}

/// The migrations not applied yet. With a dev database, those it has not recorded; without one
/// (a fresh checkout, CI), the newest file only, since older ones are likely applied somewhere
/// and an applied file must never change, not even to add the marker.
fn pending<'a>(
    files: &'a [AppMigration],
    applied: Option<&'a [i64]>,
) -> Box<dyn Iterator<Item = &'a AppMigration> + 'a> {
    match applied {
        Some(done) => Box::new(files.iter().filter(move |f| !done.contains(&f.version))),
        None => Box::new(files.last().into_iter()),
    }
}

/// The versions `.blok/dev.sqlite` applied, when it exists. Only the dev database is read, as
/// `check` must never touch (and so migrate) a production one.
async fn applied_in_dev(project_dir: &Path) -> Option<Vec<i64>> {
    let path = project_dir.join(".blok").join("dev.sqlite");
    if !path.is_file() {
        return None;
    }
    let store = SqlStore::connect(&format!("sqlite://{}", path.display()))
        .await
        .ok()?;
    let applied = store.applied_app_migrations().await;
    store.close().await;
    Some(applied.ok()?.into_iter().map(|m| m.version).collect())
}

/// The destructive statements of one migration's text, unless it carries the marker.
pub fn findings(sql: &str) -> Vec<String> {
    if sql.contains(ALLOW_MARKER) {
        return Vec::new();
    }
    let code = strip_comments_and_strings(sql).to_ascii_uppercase();
    code.split(';')
        .filter_map(|statement| {
            let words: Vec<&str> = statement.split_whitespace().collect();
            classify(&words)
        })
        .collect()
}

fn classify(words: &[&str]) -> Option<String> {
    let first = |w: &str| words.first() == Some(&w);
    let has = |pair: [&str; 2]| words.windows(2).any(|w| w == pair);
    if first("DROP") && words.get(1) == Some(&"TABLE") {
        return Some("DROP TABLE".to_owned());
    }
    if first("TRUNCATE") {
        return Some("TRUNCATE".to_owned());
    }
    if !(first("ALTER") && words.get(1) == Some(&"TABLE")) {
        return None;
    }
    if words.contains(&"RENAME") {
        return Some("RENAME".to_owned());
    }
    if has(["DROP", "COLUMN"]) {
        return Some("DROP COLUMN".to_owned());
    }
    // `ALTER COLUMN c TYPE t` or `ALTER COLUMN c SET DATA TYPE t`.
    let type_change = words.windows(5).any(|w| {
        w[0] == "ALTER" && w[1] == "COLUMN" && (w[3] == "TYPE" || (w[3] == "SET" && w[4] == "DATA"))
    });
    if type_change {
        return Some("a column type change (ALTER COLUMN ... TYPE)".to_owned());
    }
    // Postgres `ALTER TABLE t DROP c` drops a column; `DROP CONSTRAINT` keeps the data.
    let drops_column = words.windows(2).any(|w| {
        w[0] == "DROP"
            && !matches!(
                w[1],
                "CONSTRAINT" | "DEFAULT" | "NOT" | "IDENTITY" | "EXPRESSION"
            )
    });
    drops_column.then(|| "DROP COLUMN".to_owned())
}

/// The SQL with `--` and `/* */` comments and quoted strings and identifiers blanked, so a word in
/// a string (`'drop table'`) or a comment is not read as a statement.
fn strip_comments_and_strings(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut chars = sql.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '-' if chars.peek() == Some(&'-') => {
                for next in chars.by_ref() {
                    if next == '\n' {
                        break;
                    }
                }
                out.push('\n');
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut prev = ' ';
                for next in chars.by_ref() {
                    if prev == '*' && next == '/' {
                        break;
                    }
                    prev = next;
                }
                out.push(' ');
            }
            '\'' | '"' | '`' => {
                for next in chars.by_ref() {
                    if next == c {
                        break;
                    }
                }
                out.push_str(" x ");
            }
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::{AppMigration, findings, pending};

    #[test]
    fn destructive_statements_are_found_and_safe_ones_are_not() {
        for (sql, want) in [
            ("DROP TABLE orders;", "DROP TABLE"),
            ("drop table if exists orders", "DROP TABLE"),
            ("ALTER TABLE orders DROP COLUMN note;", "DROP COLUMN"),
            ("alter table orders drop note", "DROP COLUMN"),
            ("ALTER TABLE orders RENAME TO purchases;", "RENAME"),
            ("ALTER TABLE orders RENAME COLUMN a TO b;", "RENAME"),
            (
                "ALTER TABLE orders ALTER COLUMN total TYPE BIGINT;",
                "a column type change (ALTER COLUMN ... TYPE)",
            ),
            (
                "ALTER TABLE orders ALTER COLUMN total SET DATA TYPE BIGINT;",
                "a column type change (ALTER COLUMN ... TYPE)",
            ),
            ("TRUNCATE orders;", "TRUNCATE"),
        ] {
            assert_eq!(findings(sql), [want], "{sql}");
        }
        for safe in [
            "CREATE TABLE orders (id BIGINT PRIMARY KEY, note TEXT);",
            "ALTER TABLE orders ADD COLUMN note TEXT;",
            "DROP INDEX orders_by_note;",
            "ALTER TABLE orders DROP CONSTRAINT orders_total_check;",
            "ALTER TABLE orders ALTER COLUMN note DROP NOT NULL;",
            "ALTER TABLE orders ALTER COLUMN note SET DEFAULT 'x';",
            "INSERT INTO notes (body) VALUES ('drop table orders; rename');",
            "-- DROP TABLE orders;\nSELECT 1; /* ALTER TABLE t RENAME TO u */",
        ] {
            assert_eq!(findings(safe), Vec::<String>::new(), "{safe}");
        }
    }

    #[test]
    fn the_marker_accepts_a_file_and_each_statement_is_reported() {
        let sql = "DROP TABLE a;\nALTER TABLE b DROP COLUMN c;";
        assert_eq!(findings(sql), ["DROP TABLE", "DROP COLUMN"]);
        assert_eq!(
            findings(&format!("-- blok:allow-destructive\n{sql}")),
            Vec::<String>::new()
        );
    }

    #[test]
    fn pending_is_what_the_dev_database_lacks_else_the_newest_file() {
        let file = |version: i64| AppMigration {
            version,
            name: format!("{version:04}_x.sql"),
            checksum: String::new(),
            sql: String::new(),
        };
        let files = [file(1), file(2), file(3)];
        let versions = |it: Box<dyn Iterator<Item = &AppMigration> + '_>| {
            it.map(|f| f.version).collect::<Vec<_>>()
        };
        assert_eq!(versions(pending(&files, Some(&[1]))), [2, 3]);
        assert_eq!(versions(pending(&files, None)), [3]);
        assert_eq!(versions(pending(&[], None)), Vec::<i64>::new());
    }
}
