//! The database a BLOK Cloud app needs (BLOK-359): `blokctl cloud deploy` says it is missing before
//! anything is made or uploaded, with the panel's own options and the command for each, and
//! `--database` connects the one the person chose. It never chooses by itself: a database may cost.

use std::fmt::Write as _;

use blok_domain::{BlokError, ErrorCategory};
use serde_json::{Value, json};

use super::cloud_api::{Api, Redacted, seal_e2};

/// Where `--database external` reads the Postgres URL: a flag would leave it in the shell's history.
pub(crate) const URL_ENV: &str = "BLOK_CLOUD_DATABASE_URL";
const NODE: &str = "cli.cloud";

/// Whose database the app gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum DatabaseKind {
    /// BLOK Postgres, billed by BLOK Cloud with your usage.
    Managed,
    /// A new database in your own Neon account.
    Neon,
    /// A new database in your own Supabase account.
    Supabase,
    /// A new database in your own Prisma account.
    Prisma,
    /// A Postgres you already run: its URL goes in `BLOK_CLOUD_DATABASE_URL`.
    External,
}

impl DatabaseKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Managed => "managed",
            Self::Neon => "neon",
            Self::Supabase => "supabase",
            Self::Prisma => "prisma",
            Self::External => "external",
        }
    }
}

/// The database `cloud deploy --database` connects.
#[derive(Debug)]
pub struct DatabaseChoice {
    kind: DatabaseKind,
    account: Option<String>,
    url: Option<Redacted>,
}

impl DatabaseChoice {
    /// The choice in `--database` and `--database-account`; refuses `external` without its URL.
    pub fn from_flags(
        kind: Option<DatabaseKind>,
        account: Option<&str>,
    ) -> Result<Option<Self>, BlokError> {
        let url = std::env::var(URL_ENV).ok();
        Self::new(kind, account, url)
    }

    fn new(
        kind: Option<DatabaseKind>,
        account: Option<&str>,
        url: Option<String>,
    ) -> Result<Option<Self>, BlokError> {
        let Some(kind) = kind else { return Ok(None) };
        let external = kind == DatabaseKind::External;
        let url = url.map(|u| u.trim().to_owned()).filter(|u| !u.is_empty());
        if external && url.is_none() {
            return Err(BlokError::invalid_input(
                format!("--database external reads the Postgres URL from {URL_ENV}, which is not set"),
                NODE,
            )
            .with_remediation(format!(
                "set {URL_ENV}=postgres://user:password@host:5432/database for this command; it is sealed before it leaves"
            )));
        }
        Ok(Some(Self {
            kind,
            account: account.map(ToOwned::to_owned),
            url: url.filter(|_| external).map(Redacted),
        }))
    }
}

/// Gives the linked project the chosen database, unless `link` says it has one already.
pub(crate) async fn connect(
    api: &mut Api,
    link: &Value,
    choice: &DatabaseChoice,
) -> Result<(), BlokError> {
    if link["has_database"] == json!(true) {
        eprintln!("blok cloud: the project already has its database; --database changes nothing");
        return Ok(());
    }
    let mut body = json!({ "provider": choice.kind.as_str() });
    if let Some(account) = &choice.account {
        body["integration_id"] = json!(account);
    }
    if let Some(url) = &choice.url {
        let key = api.get("/v1/keys/cli", "read the panel's key").await?;
        let kid = key["kid"].as_str().unwrap_or_default();
        body["database_url"] = json!(seal_e2(&url.0, kid, &key["jwk"])?);
    }
    let id = link["project_id"].as_str().unwrap_or_default();
    let path = format!("/v1/projects/{id}/database");
    match api.post(&path, &body, "connect the database").await {
        Ok(_) => eprintln!(
            "blok cloud: connected its database ({})",
            choice.kind.as_str()
        ),
        // A panel older than `has_database` says it here.
        Err(e) if e.code == "already_connected" => {}
        Err(e) => {
            return Err(e.with_remediation(
                "nothing was deployed; `blokctl cloud databases` lists the databases you can use",
            ));
        }
    }
    Ok(())
}

/// `refused` (the panel's `database_required`) with every database the person can choose and the
/// command for each.
pub(crate) async fn missing(
    api: &mut Api,
    refused: BlokError,
    app: &str,
    region: Option<&str>,
) -> BlokError {
    let Ok(options) = options(api, region).await else {
        return refused.with_remediation(
            "connect one with `--database <managed|neon|supabase|prisma|external>`",
        );
    };
    BlokError::new(
        "database_required",
        format!("{app} needs a Postgres database, and none is connected. Nothing was created or uploaded"),
        NODE,
        ErrorCategory::Validation,
    )
    .with_remediation(format!(
        "choose one and run the same command again with its flag. A database may cost money: an agent asks the person first.\n{}",
        describe(&options, &api.session.url)
    ))
}

async fn options(api: &mut Api, region: Option<&str>) -> Result<Value, BlokError> {
    let mut query = String::new();
    if let Some(region) = region {
        let ask = reqwest::Url::parse_with_params("http://panel/", [("region", region)]);
        query = ask
            .ok()
            .and_then(|u| u.query().map(|q| format!("?{q}")))
            .unwrap_or_default();
    }
    api.get(
        &format!("/v1/database-options{query}"),
        "read the databases you can use",
    )
    .await
}

/// `blokctl cloud databases`: what a new app can use, or the panel's JSON.
pub(crate) async fn list(
    api: &mut Api,
    region: Option<&str>,
    as_json: bool,
) -> Result<String, BlokError> {
    let options = options(api, region).await?;
    if as_json {
        return Ok(format!(
            "{}\n",
            serde_json::to_string_pretty(&options).unwrap_or_default()
        ));
    }
    Ok(format!(
        "Databases for a new app, with the flag of `blokctl cloud deploy`:\n{}\n",
        describe(&options, &api.session.url)
    ))
}

/// One line per database: the flag and what it is.
fn describe(options: &Value, panel: &str) -> String {
    let can_connect = options["can_connect"] == json!(true);
    if !can_connect {
        return "  only an admin or owner of the team can connect a database: ask one of them"
            .to_owned();
    }
    let mut out = String::new();
    let offer = &options["managed_offer"];
    if offer.is_object() {
        let price = |key: &str| offer[key].as_f64().unwrap_or_default();
        let _ = writeln!(
            out,
            "  --database managed: BLOK Postgres, on your BLOK Cloud bill (US${:.2} per compute hour, US${:.2} per GB a month)",
            price("cu_hour_usd"),
            price("gb_month_usd")
        );
    }
    let accounts = options["accounts"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    for account in accounts {
        let kind = account["kind"].as_str().unwrap_or_default();
        let twins = accounts
            .iter()
            .filter(|a| a["kind"] == account["kind"])
            .count();
        let pick = if twins > 1 {
            format!(
                " --database-account {}",
                account["id"].as_str().unwrap_or_default()
            )
        } else {
            String::new()
        };
        let _ = writeln!(
            out,
            "  --database {kind}{pick}: a new database in your {kind} account \"{}\", billed by it",
            account["name"].as_str().unwrap_or(kind)
        );
    }
    let _ = writeln!(
        out,
        "  --database external: a Postgres you already run, its URL in {URL_ENV}"
    );
    if accounts.is_empty() {
        let _ = writeln!(
            out,
            "  or connect a Neon, Supabase or Prisma account in the panel's database step: {panel}/projects/new"
        );
    }
    out.trim_end().to_owned()
}

#[cfg(test)]
#[path = "cloud_database_tests.rs"]
mod tests;
