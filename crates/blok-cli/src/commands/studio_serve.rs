//! `blokctl studio serve`: the Studio of a deployed app in a process of its own (BLOK-453), from the
//! app's own image. It serves none of the app's routes and starts none of its workers; what
//! somebody does in it is left in the database for the app ([`super::studio_asks`]).

use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use blok_domain::{BlokError, ErrorCategory};

use blok_engine::studio_access::StudioAccess;
use blok_server::Readiness;
use blok_store_sql::SqlStore;
use blok_triggers::SystemBinaryProbe;

use super::dev::{
    ServerParts, StudioAlone, Surface, assemble_server, connect_stores, shutdown_signal,
};
use super::engine_loader::SharedWorkers;
use super::obs::wire::Observability;
use super::queue::now_ms;
use crate::assistant::{OwnModel, Served};
use crate::project::BlokProjectConfig;
use crate::studio_git::GitFiles;

const MAKE_ONE: &str = "blokctl studio keys add --name <who>";

#[derive(Debug)]
pub struct StudioServe {
    pub host: String,
    pub port: Option<u16>,
    pub db: Option<String>,
    pub app: Option<String>,
    pub tickets: Option<String>,
    pub studio_dir: Option<PathBuf>,
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

fn refused(code: &str, message: String) -> BlokError {
    BlokError::new(code, message, "studio.serve", ErrorCategory::Configuration)
}

/// Whether the operator lets what a person types reach the server's own network.
pub(super) fn reaches_private() -> bool {
    env("BLOK_HTTP_ALLOW_PRIVATE").is_some_and(|said| matches!(said.trim(), "1" | "true"))
}

/// Who writes a workflow asked for in words, with the account each person keeps in their browser. The
/// app's own secrets seal it: with none, it lasts until this process ends.
pub(super) fn assistant(
    dir: &Path,
    jwt_secret: Option<&str>,
    files: Arc<GitFiles>,
) -> Result<OwnModel, BlokError> {
    let key = crate::sealed::find_key(dir, &env, crate::project::home_dir().as_deref())?;
    let secret = key.as_ref().map(|key| &key[..]);
    let secret = secret.or_else(|| jwt_secret.map(str::as_bytes));
    let served = Served::new(secret, reaches_private())?;
    Ok(OwnModel::published(Arc::new(served), "", files))
}

pub async fn cmd_studio_serve(dir: &Path, opts: StudioServe) -> Result<String, BlokError> {
    if let Err(e) = blok_triggers::hide_from_own_user() {
        eprintln!("blok: handlers may read this process's environment: {e}");
    }
    let port = opts.port.or_else(|| env("PORT")?.parse().ok());
    let address = format!("{}:{}", opts.host, port.unwrap_or(4000));
    if let Some(panel) = &opts.tickets {
        let studio_dir = opts.studio_dir.as_deref();
        return super::studio_tickets::serve(&address, panel, studio_dir).await;
    }
    let project = BlokProjectConfig::load(dir)?;
    let app = opts.app.or_else(|| env("BLOK_APP_URL"));
    let app = app.map(|url| app_address(&url)).transpose()?;
    let db = opts.db.or_else(|| env("DATABASE_URL"));
    let stores = connect_stores(dir, db.as_deref(), false).await?;
    needs_a_key(&stores.sql, &opts.host).await?;
    let mut surface = Surface::production(env("BLOK_JWT_SECRET"), true, false)?;
    surface.alone = Some(StudioAlone { app_url: app });
    let probe = Arc::new(SystemBinaryProbe::new());
    let studio_dir = opts.studio_dir.as_deref();
    let parts = ServerParts::new(dir, &project, studio_dir, probe, stores, surface)?;
    let workers = SharedWorkers {
        mode: Some("serve"),
        ..SharedWorkers::default()
    };
    let server = assemble_server(&parts, &workers).await?.server;
    let readiness = parts.obs.readiness();
    listen(&address, server, readiness).await?;
    Ok("Studio stopped.\n".to_owned())
}

/// `--app`: an address and nothing else, since it is asked for `/ready`.
fn app_address(url: &str) -> Result<String, BlokError> {
    let known = reqwest::Url::parse(url.trim()).ok();
    let web = known.filter(|url| matches!(url.scheme(), "http" | "https") && url.has_host());
    let web = web.ok_or_else(|| {
        let message =
            format!("--app is the app's address, such as https://app.example.com, not \"{url}\".");
        refused("invalid_app_address", message)
    })?;
    Ok(web.origin().ascii_serialization())
}

/// Whoever reaches the port meets a sign-in; with no key made, nobody could pass it and nobody
/// has thought about who may.
async fn needs_a_key(sql: &SqlStore, host: &str) -> Result<(), BlokError> {
    let now = now_ms();
    if sql.keys().await?.iter().any(|key| key.opens(now)) {
        return Ok(());
    }
    if is_this_machine(host) {
        eprintln!("blok: Studio asks for a key and there is none yet. Make one: {MAKE_ONE}");
        return Ok(());
    }
    let message = format!(
        "Studio would answer on {host}, which others reach, and it has no key. Make one first, on the same database: {MAKE_ONE}"
    );
    Err(refused("studio_needs_key", message))
}

fn is_this_machine(host: &str) -> bool {
    let address = host.trim_matches(['[', ']']).parse::<IpAddr>();
    host == "localhost" || address.is_ok_and(|ip| ip.is_loopback())
}

async fn listen(
    address: &str,
    server: blok_server::BlokServer,
    readiness: Readiness,
) -> Result<(), BlokError> {
    let listener = tokio::net::TcpListener::bind(address).await;
    let listener = listener.map_err(|e| {
        refused(
            "server_bind_failed",
            format!("Failed to bind {address}: {e}"),
        )
    })?;
    let at = listener
        .local_addr()
        .map_or_else(|_| address.to_owned(), |at| at.to_string());
    let hub = Arc::clone(server.realtime_hub());
    let router = Observability::mount(server.into_router(), readiness.clone());
    let router = super::dev::named_deploy(router);
    eprintln!("Studio, apart from the app, on http://{at}/__blok/studio");
    axum::serve(
        listener,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        shutdown_signal().await;
        readiness.drain();
        hub.close();
    })
    .await
    .map_err(|e| BlokError::unexpected(format!("Studio exited: {e}"), "studio.serve"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_this_machines_own_addresses_go_without_a_key() {
        for host in ["127.0.0.1", "127.0.0.2", "::1", "[::1]", "localhost"] {
            assert!(is_this_machine(host), "{host}");
        }
        for host in ["0.0.0.0", "::", "10.0.0.4", "studio.example.com", ""] {
            assert!(!is_this_machine(host), "{host}");
        }
    }

    #[test]
    fn the_apps_address_is_an_origin() {
        let of = |url| app_address(url).map_err(|e| e.code);
        assert_eq!(
            of("https://a.example/x?y").ok().as_deref(),
            Some("https://a.example")
        );
        assert_eq!(
            of("http://localhost:8080/").ok().as_deref(),
            Some("http://localhost:8080")
        );
        assert!(of("a.example").is_err() && of("file:///etc").is_err());
    }
}
