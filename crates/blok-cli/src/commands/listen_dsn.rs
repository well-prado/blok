//! Where `serve` keeps its `LISTEN` connections (BLOK-409). A pooler in transaction mode gives each
//! statement any server connection, so a `LISTEN` sent through it hears nothing and says nothing:
//! realtime events, the `ctx.kv` cache and worker wake-ups then stay on one replica. Those few
//! connections go straight to the server; every other one keeps the pooler's address.

use std::sync::Arc;
use std::time::Duration;

use blok_domain::BlokError;
use blok_store_sql::SqlStore;

/// The server's own address, for a database reached through a pooler.
const LISTEN_URL: &str = "BLOK_DB_LISTEN_URL";
/// How long a notice sent through the pool may take to come back.
const ECHO_WITHIN: Duration = Duration::from_secs(5);

/// The address to `LISTEN` at, for the database at `dsn`: `BLOK_DB_LISTEN_URL`, else the direct
/// address of a Neon pooler, else `dsn` itself.
pub(crate) fn listen_dsn(dsn: &str) -> Result<String, BlokError> {
    choose(dsn, std::env::var(LISTEN_URL).ok().as_deref())
}

fn choose(dsn: &str, given: Option<&str>) -> Result<String, BlokError> {
    let Some(given) = given.map(str::trim).filter(|url| !url.is_empty()) else {
        return Ok(direct_neon(dsn).unwrap_or_else(|| dsn.to_owned()));
    };
    if given.starts_with("postgres://") || given.starts_with("postgresql://") {
        return Ok(given.to_owned());
    }
    Err(BlokError::invalid_input(
        format!("{LISTEN_URL} must be a postgres:// URL"),
        "cli.serve",
    ))
}

/// Neon serves its pooler at `<endpoint>-pooler.<region>.neon.tech` and the server at the same
/// name without `-pooler`. None for any other address.
fn direct_neon(dsn: &str) -> Option<String> {
    let after_scheme = dsn.find("://")? + 3;
    let authority_end = dsn[after_scheme..]
        .find(['/', '?'])
        .map_or(dsn.len(), |at| after_scheme + at);
    // The password may hold anything but `@`: the host starts after the last one.
    let host_start = dsn[after_scheme..authority_end]
        .rfind('@')
        .map_or(after_scheme, |at| after_scheme + at + 1);
    let host = &dsn[host_start..authority_end];
    let name = host.split(':').next()?;
    let (endpoint, rest) = name.split_once('.')?;
    if !rest.ends_with("neon.tech") {
        return None;
    }
    let direct = endpoint.strip_suffix("-pooler")?;
    Some(format!(
        "{}{direct}{}",
        &dsn[..host_start],
        &dsn[host_start + endpoint.len()..]
    ))
}

/// Says so when a notice sent through the pool does not reach a `LISTEN` at `listen_at`: without
/// this, an app behind an unknown pooler loses other replicas' events in silence.
pub(crate) fn check(sql: &Arc<SqlStore>, listen_at: Option<&str>) {
    let Some(listen_at) = listen_at.map(str::to_owned) else {
        return;
    };
    let sql = Arc::clone(sql);
    tokio::spawn(async move {
        if let Ok(false) = sql.hears_itself(&listen_at, ECHO_WITHIN).await {
            eprintln!(
                "blok: warning: LISTEN hears nothing at the database's address, probably a pooler in transaction mode: realtime events, the kv cache and worker wake-ups stay on this replica. Set {LISTEN_URL} to the server's own address"
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use super::{choose, direct_neon};

    #[test]
    fn a_neon_pooler_is_listened_to_past_it() {
        // Put together here: a whole address in the source reads as a leaked secret to scanners.
        let password = "p-pooler.x";
        let at = |host: &str| format!("postgresql://u:{password}@{host}/app?sslmode=require");
        for (pooled, direct) in [
            (
                "ep-cool-1a2b-pooler.us-east-2.aws.neon.tech",
                "ep-cool-1a2b.us-east-2.aws.neon.tech",
            ),
            ("ep-a-pooler.eu.neon.tech:5432", "ep-a.eu.neon.tech:5432"),
        ] {
            assert_eq!(choose(&at(pooled), None).unwrap_or_default(), at(direct));
        }
    }

    #[test]
    fn any_other_address_stays() {
        for dsn in [
            "postgres://u:p@ep-cool-1a2b.us-east-2.aws.neon.tech/app",
            "postgres://u:p@db-pooler.example.com/app",
            "postgres://u:p@localhost/app",
            "postgres:///app?host=/run/postgresql",
        ] {
            assert_eq!(direct_neon(dsn), None, "{dsn}");
            assert_eq!(choose(dsn, None).ok().as_deref(), Some(dsn));
        }
    }

    #[test]
    fn the_given_address_wins_and_must_be_postgres() {
        let pooled = "postgres://u:p@ep-a-pooler.eu.neon.tech/app";
        assert_eq!(
            choose(pooled, Some(" postgres://u:p@db:5432/app "))
                .ok()
                .as_deref(),
            Some("postgres://u:p@db:5432/app")
        );
        assert_eq!(
            choose(pooled, Some("")).ok().as_deref(),
            Some("postgres://u:p@ep-a.eu.neon.tech/app")
        );
        assert!(choose(pooled, Some("db.example.com")).is_err());
    }
}
