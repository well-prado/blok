//! What an agent may read and write in a draft. A workflow, a query, a template, a schema and a
//! test are data that BLOK runs under its own rules. The code of a node runs with every right of
//! the person at the machine, so an agent writes it only when they said so (`--allow-code`).

/// The longest file a tool reads or writes.
pub(super) const MAX_FILE: usize = 512 * 1024;

/// A path of the project in its one spelling, or why it is none.
pub(super) fn clean(path: &str) -> Result<String, String> {
    let path = path.trim().trim_start_matches("./");
    let odd =
        |c: char| c.is_control() || matches!(c, '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|');
    if path.is_empty() || path.len() > 240 || path.contains(odd) {
        return Err(format!(
            "\"{path}\" is not a path of the project, such as workflows/v1/orders/create/create.json"
        ));
    }
    for part in path.split('/') {
        if part.is_empty() || part.starts_with('.') || part.ends_with(['.', ' ']) {
            return Err(format!(
                "\"{path}\" is not a path a draft has: no empty part, no \"..\", and no hidden file or folder"
            ));
        }
    }
    Ok(path.to_owned())
}

/// Whether a file of the project stays out of a draft, and so out of every tool: secrets, hidden
/// files (`.blok`, `.env`, `.npmrc`), keys, dependencies and builds.
pub(super) fn hidden(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel).to_ascii_lowercase();
    let key = [
        ".pem",
        ".key",
        ".p12",
        ".pfx",
        ".jks",
        ".sqlite",
        ".db",
        ".secret.json",
    ];
    rel.split('/').any(|part| part.starts_with('.'))
        || crate::commands::cloud_api::skipped(rel)
        || key.iter().any(|end| name.ends_with(end))
}

/// Why an agent may not write `path`; `known` when the project already has it.
pub(super) fn writable(path: &str, known: bool, allow_code: bool) -> Result<(), String> {
    let folder = path.split('/').next().unwrap_or_default();
    let ends = |ends: &[&str]| ends.iter().any(|end| path.ends_with(end));
    if hidden(path) {
        return Err(format!(
            "{path} is a secret or a hidden file, which no tool touches"
        ));
    }
    if folder == "migrations" && known {
        return Err(format!(
            "{path} may have run already, and an applied migration never changes: write a new one with the next number"
        ));
    }
    let data = match folder {
        "workflows" | "schemas" | "dashboards" => ends(&[".json"]),
        "queries" | "migrations" | "seeds" => ends(&[".sql"]),
        "templates" => ends(&[".html", ".txt", ".md", ".xml", ".json", ".csv", ".svg"]),
        "nodes" => ends(&[".test.json"]),
        _ => false,
    };
    let code = match folder {
        "nodes" => true,
        "workflows" => ends(&[".ts", ".rs"]),
        _ => false,
    };
    match (data, code) {
        (true, _) => Ok(()),
        (false, true) if allow_code => Ok(()),
        (false, true) => Err(format!(
            "{path} is code, which would run with the rights of the person at this machine. Look for a ready node with search_catalog; if there is none, say what is missing: the person can start the server with --allow-code"
        )),
        (false, false) => Err(format!(
            "{path} is not one of the files an agent writes: workflows/*.json, their *.test.json, queries/, migrations/ and seeds/ (*.sql), templates/, schemas/ and dashboards/. Say what should change in the others, and the person does it"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::{clean, hidden, writable};

    #[test]
    fn a_path_stays_in_the_draft_and_away_from_hidden_files() {
        assert_eq!(clean("./queries/a.sql"), Ok("queries/a.sql".to_owned()));
        for bad in [
            "",
            "/etc/passwd",
            "../x",
            "queries/../../x",
            "a//b",
            ".blok/x",
            "queries/.env",
            "C:/x",
            "a\\b",
            "queries/a.sql.",
            "a\0b",
            "workflows/./x",
        ] {
            assert!(clean(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn an_agent_writes_data_and_code_only_when_told() {
        for data in [
            "workflows/v1/a/a.json",
            "workflows/v1/a/a.test.json",
            "queries/a.sql",
            "migrations/0002_a.sql",
            "templates/mail/a.html",
            "schemas/a.json",
            "nodes/v1/slack/send/send.test.json",
        ] {
            assert_eq!(writable(data, false, false), Ok(()), "{data}");
        }
        for code in [
            "nodes/v1/a/a.mjs",
            "nodes/v1/a/a.contract.json",
            "workflows/v1/a/a.ts",
        ] {
            assert!(writable(code, false, false).is_err(), "{code}");
            assert_eq!(writable(code, false, true), Ok(()), "{code}");
        }
        for never in [
            "blok.json",
            "blok.lock",
            "package.json",
            "Dockerfile",
            "client/src/main.tsx",
            "templates/run.js",
            "queries/x.secret.json",
            "nodes/v1/a/key.pem",
            "bunfig.toml",
        ] {
            assert!(writable(never, false, true).is_err(), "{never}");
        }
        assert!(writable("migrations/0001_a.sql", true, true).is_err());
    }

    #[test]
    fn secrets_and_hidden_files_never_enter_a_draft() {
        for out in [
            ".blok/connections.secret.json",
            ".env.local",
            "client/.npmrc",
            "certs/site.key",
            "node_modules/x/index.js",
            "data/app.sqlite",
            "x.secret.json",
            ".git/config",
        ] {
            assert!(hidden(out), "{out}");
        }
        assert!(!hidden("workflows/v1/a/a.json"));
    }
}
