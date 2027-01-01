//! Native Rust `blokctl` CLI library (Ring 4).
//!
//! Zero `process::exit()` inside commands: every handler returns `Result<String, BlokError>` and
//! accepts `HostBinaryProbe` via DIP for deterministic testing across simulated host OSes.
#![forbid(unsafe_code)]

/// `eprintln!` that hands stderr the whole line in one write. std's writes each format piece
/// apart (stderr is unbuffered), so container logs showed one line as several entries.
macro_rules! eprintln {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let line = format!("{}\n", format_args!($($arg)*));
        let _ = std::io::stderr().lock().write_all(line.as_bytes());
    }};
}

pub mod agent_docs;
mod assistant;
mod bun_only;
mod capabilities;
pub mod commands;
pub mod connection_store;
mod contract_refs;
mod draft;
mod eval;
mod inside;
pub mod isolation;
mod isolation_imports;
mod isolation_names;
mod journal_key;
mod json_lines;
mod json_merge;
mod mcp;
mod node_types;
pub mod project;
mod schema_notes;
pub mod sealed;
mod site_content;
mod studio_git;
mod workflow_types;

use std::path::{Path, PathBuf};

use blok_domain::BlokError;
use blok_engine::HostBinaryProbe;
use clap::{Parser, Subcommand};

use crate::commands::blueprint::{NewApp, cmd_blueprints_list, cmd_blueprints_show, cmd_new_app};
use crate::commands::build::cmd_build;
use crate::commands::catalog::{
    cmd_add_connector, cmd_add_recipe, cmd_catalog_search, cmd_remove_connector,
    cmd_upgrade_connector,
};
use crate::commands::client::cmd_add_spa;

use crate::commands::cloud::{CloudDeployOptions, Tier, cmd_cloud_deploy, cmd_cloud_logs};
use crate::commands::cloud_database::DatabaseKind;
use crate::commands::deploy::cmd_deploy_init;
use crate::commands::deps::{cmd_deps_add, cmd_deps_lock, cmd_deps_ls};
use crate::commands::dev::{DevOptions, ServeOptions, cmd_serve};
use crate::commands::live_report::Live;
use crate::commands::migrate::{cmd_migrate_new, cmd_migrate_status, cmd_migrate_up};
use crate::commands::monitor::{MonitorOptions, cmd_monitor};
use crate::commands::node_catalog::{
    cmd_node_add, cmd_node_remove, cmd_node_search, cmd_node_upgrade,
};
use crate::commands::node_properties::PropertyRun;
use crate::commands::node_publish::{PublishOptions, cmd_node_publish};
use crate::commands::node_test::cmd_test_builtin;
use crate::commands::obs::{
    AlertsOptions, cmd_obs_add_with, cmd_obs_add_with_backend, cmd_obs_import_grafana,
    cmd_obs_list, cmd_obs_remove, cmd_obs_status,
};
use crate::commands::runtime::{
    cmd_doctor, cmd_init, cmd_runtime_add, cmd_runtime_list, cmd_runtime_remove,
};
use crate::commands::scaffold::{cmd_new_node, cmd_new_workflow};
use crate::commands::studio::{StudioStart, cmd_studio};
use crate::commands::upgrade::{UpgradeOptions, cmd_upgrade};
use crate::commands::workflow::{
    cmd_add_block_with, cmd_blocks_list, cmd_check, cmd_connection_add, cmd_connection_list,
    cmd_connection_remove, cmd_install, cmd_openapi, cmd_publish, cmd_remove_block, cmd_run,
    cmd_upgrade_block,
};

#[derive(Debug, Parser)]
#[command(
    name = "blokctl",
    version,
    about = "BLOK 3: build, check, run and deploy backend workflows"
)]
pub struct Cli {
    /// Project working directory (defaults to current directory).
    #[arg(long, global = true)]
    pub cwd: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Create a new Blok project in `./<name>` and check selected runtimes on this machine.
    Init {
        /// Project name and folder to create. Omit it to initialize the current directory.
        #[arg(default_value = ".")]
        name: String,
        /// Comma-separated runtime ids (e.g. `runtime.wasi,runtime.nodejs,runtime.python3`).
        #[arg(long, value_delimiter = ',')]
        runtimes: Vec<String>,
        /// Overwrite an existing `blok.json` and starter files.
        #[arg(long)]
        force: bool,
    },
    /// Manage modular pluggable runtimes for this project.
    Runtime {
        #[command(subcommand)]
        action: RuntimeAction,
    },
    /// Scaffold a new custom node (`domain/name@1`) or HTTP workflow, or a whole app from a
    /// blueprint: `blokctl new <app> --blueprint <name>`.
    #[command(args_conflicts_with_subcommands = true)]
    New {
        #[command(subcommand)]
        target: Option<NewTarget>,
        /// The app's folder to create (`.` for the current one), with `--blueprint`.
        app: Option<String>,
        /// A blueprint (`blokctl blueprints list`), `name` or `name@version` from a catalog.
        #[arg(long)]
        blueprint: Option<String>,
        /// A catalog folder or git URL for the blueprint and its connectors and recipes.
        #[arg(long)]
        from: Option<String>,
        /// Overwrite an existing `blok.json` and starter files.
        #[arg(long)]
        force: bool,
    },
    /// Whole systems to start from: `blokctl new <app> --blueprint <name>`.
    Blueprints {
        #[command(subcommand)]
        action: BlueprintsAction,
    },
    /// Check host runtimes, blok.lock SRI integrity, static workflow contracts and security fixes
    /// of official blocks.
    ///
    /// It warns, without failing, about an installed `@blok/*` block that lacks a security fix or
    /// whose upgrade was left with a conflict. It asks no server: it knows the fixes released up
    /// to this blokctl's own version.
    Doctor {
        /// Run only the reuse lint: custom nodes that look like a built-in node, an `@blok/*`
        /// block or a catalog connector, and how many steps run ready-made nodes. Fails while a
        /// finding has no answer in its contract's `"reuse": { "checked", "why" }`.
        #[arg(long)]
        reuse: bool,
        /// With `--reuse`: also fail while fewer than this percent of the steps run built-in or
        /// ready-made (block, connector, package) nodes.
        #[arg(long, value_name = "PERCENT", requires = "reuse", value_parser = clap::value_parser!(u32).range(0..=100))]
        min: Option<u32>,
        /// Run only the workflow lint: copies of a workflow made for one more route, names that are
        /// not the file's or end in a number, no description, a write with no `body` schema. Fails
        /// while there is a finding.
        #[arg(long, conflicts_with = "reuse")]
        workflows: bool,
        /// With `--reuse` or `--workflows`: print the report as JSON (on failure, the error message
        /// is that JSON).
        #[arg(long)]
        json: bool,
    },
    /// Statically check all workflows and emit `.blok/project-workflow.schema.json`.
    Check {
        /// Describe `queries/*.sql` on a fresh database of this Postgres server (migrated, then
        /// dropped) instead of a scratch SQLite file, to type `db/query@1` rows.
        #[arg(long, value_name = "POSTGRES_URL")]
        db: Option<String>,
        /// Print one JSON report: each problem and warning with its code, workflow, entry, field,
        /// file, lines and what to do (on failure, the error message is that JSON).
        #[arg(long)]
        json: bool,
    },
    /// Generate `OpenAPI` 3.1 JSON for all HTTP workflows.
    Openapi {
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Install a package (WASI or node) into `blok.lock`, checked by its SRI hash.
    Install {
        package: String,
        #[arg(long)]
        registry_dir: Option<PathBuf>,
        /// Remote HTTP/HTTPS registry base URL (e.g. `https://registry.blok.dev`).
        #[arg(long)]
        registry_url: Option<String>,
        /// Optional bearer token for private registries.
        #[arg(long)]
        token: Option<String>,
        #[arg(long)]
        require_provenance: bool,
    },
    /// Publish a package folder, with its SRI hashes, to a remote HTTP/HTTPS registry.
    Publish {
        /// Directory containing `package.json`, `contract.json`, and the artifact binary.
        dir: PathBuf,
        #[arg(long)]
        registry_url: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// List the official blocks (auth, billing, mail, ...).
    Blocks {
        #[command(subcommand)]
        action: BlocksAction,
    },
    /// Search the BLOK connector catalog (`Slack`, `Stripe`, `MongoDB`, `OpenAI`, ...).
    Catalog {
        #[command(subcommand)]
        action: CatalogAction,
    },
    /// One node at a time from the BLOK catalog: search, add, upgrade, remove, and publish one
    /// of the app's nodes to a catalog.
    Node {
        #[command(subcommand)]
        action: NodeAction,
    },
    /// Copy a block (`@blok/auth`, ...), a connector or a recipe into the app, as code you own.
    Add {
        #[command(subcommand)]
        target: BlockAddTarget,
    },
    /// Upgrade to the newest BLOK 3 release: `blokctl` itself (SHA-256 checked), then the project
    /// (ejected blocks and connectors, AGENTS.md/CLAUDE.md, deploy files, `@blokjs/*` packages;
    /// 3-way merged, your edits kept) with the notes of every release since. `upgrade block` and
    /// `upgrade connector` upgrade just one.
    #[command(args_conflicts_with_subcommands = true)]
    Upgrade {
        #[command(subcommand)]
        target: Option<BlockTarget>,
        #[command(flatten)]
        args: UpgradeArgs,
    },
    /// Remove a block from the app, except the files you changed.
    Remove {
        #[command(subcommand)]
        target: BlockRemoveTarget,
    },
    /// Manage the credentials of outside services (`.blok/connections.secret.json`).
    Connection {
        #[command(subcommand)]
        action: ConnectionAction,
    },
    /// Run the tests each node carries beside its contract (`<name>.test.json`), in every language.
    Test {
        /// Only nodes whose id or test file path contains one of these (all when none).
        filters: Vec<String>,
        /// Print the report as JSON (`passed`, `failed`, `untested`, `files`).
        #[arg(long)]
        json: bool,
        /// Print each result as a line of JSON as it comes, and the report in the last one
        /// (`{"event": "end"}`): what Studio follows.
        #[arg(long, conflicts_with = "json", conflicts_with = "builtin")]
        live: bool,
        /// Run the cases the built-in standard library nodes carry (`crypto/hash@1`, ...) instead
        /// of the project's; needs no project.
        #[arg(long)]
        builtin: bool,
        /// Also check every contract `properties` entry against inputs generated from its input
        /// schema, shrinking a breaking input to the smallest one (ADR 0040).
        #[arg(long)]
        properties: bool,
        /// The seed generated inputs come from (`--properties`); the same seed gives the same inputs.
        #[arg(long, default_value_t = 1)]
        seed: u64,
        /// How many inputs each node's properties are checked on (`--properties`).
        #[arg(long, default_value_t = 200)]
        cases: u32,
        /// A Postgres server (`postgres://user@host/db`) to run the benches on: each test file and
        /// property check gets a fresh database there, migrated, and dropped afterwards (the login
        /// needs CREATEDB). Defaults to `BLOK_TEST_DATABASE_URL`, else a fresh SQLite file each.
        #[arg(long)]
        db: Option<String>,
        /// Also write the report as `JUnit` XML to this file (CI), passed or failed.
        #[arg(long)]
        junit: Option<PathBuf>,
        /// Run this workflow under every fault of the fault kit instead: a crash before
        /// and after each step with effects, a step or an undo delivered twice, a lost lease, the run
        /// stopped, a step failing for good; fails when a run did not end once or ran a step twice.
        #[arg(long, value_name = "WORKFLOW_ID")]
        faults: Option<String>,
        /// The workflow's input for `--faults` (JSON, its `request`: `{"body": {..}}`; `-` reads it
        /// from stdin).
        #[arg(long, requires = "faults")]
        input: Option<String>,
        /// Run `--faults` as this signed-in subject (`${auth.subject}`), as `dev:<subject>` would.
        #[arg(long, requires = "faults", value_name = "SUBJECT")]
        auth: Option<String>,
    },
    /// Ask a workflow every case of its `<name>.eval.json`, score the answers and compare them with
    /// the last round kept in `evals/`.
    Eval {
        /// The workflow (`workflows/ai/classify@1`, or `ai/classify`).
        workflow: String,
        /// Only the cases with this in their name; the round is not kept.
        #[arg(long)]
        only: Option<String>,
        /// Do not ask before spending.
        #[arg(long)]
        yes: bool,
        /// Start no more cases once this much was spent (in the currency of blok.json `ai.prices`);
        /// agrees to spend up to there.
        #[arg(long, value_name = "MONEY", value_parser = positive)]
        max_cost: Option<f64>,
        /// Fail when a metric averages less than this (0 to 1).
        #[arg(long, value_name = "SCORE", value_parser = share)]
        min: Option<f64>,
        /// Fail when a metric fell more than this since the round before (0 to 1).
        #[arg(long, value_name = "SCORE", value_parser = share)]
        max_drop: Option<f64>,
        /// The round to compare with, by its file's name in `evals/`; the newest when absent.
        #[arg(long, value_name = "ROUND")]
        against: Option<String>,
        /// Do not keep the round.
        #[arg(long)]
        no_save: bool,
        /// How many cases are asked at once.
        #[arg(long, default_value_t = 4)]
        parallel: usize,
        #[arg(long)]
        json: bool,
        /// A Postgres server for the round's throwaway database, as for `blokctl test`.
        #[arg(long)]
        db: Option<String>,
        /// Do not run: add this run of the app to the cases.
        #[arg(long, value_name = "RUN_ID", conflicts_with_all = ["only", "yes", "max_cost", "min", "max_drop", "against"])]
        add_run: Option<String>,
        /// The app that kept the run of `--add-run` (`BLOK_STUDIO_TOKEN` signs in to a served one).
        #[arg(long, default_value = "http://127.0.0.1:3000", requires = "add_run")]
        app: String,
    },
    /// Check every proved node (contract "proof"): run its prover on its spec in a fresh
    /// folder, accept only theorems resting on the prover's own axioms, check its properties on
    /// the handler, and write the receipt to blok.lock.
    Prove {
        /// Only nodes whose id contains one of these (all proved nodes when none).
        filters: Vec<String>,
        /// Accept a spec or a theorem list that changed since the receipt (review the change first:
        /// a weaker claim proves less).
        #[arg(long)]
        update: bool,
        /// Print the report as JSON (`passed`, `failed`, `proofs`).
        #[arg(long)]
        json: bool,
        /// Print each result as a line of JSON as it comes, and the report in the last one
        /// (`{"event": "end"}`): what Studio follows.
        #[arg(long, conflicts_with = "json")]
        live: bool,
        /// A Postgres server (`postgres://user@host/db`) to run the benches on: each test file and
        /// property check gets a fresh database there, migrated, and dropped afterwards (the login
        /// needs CREATEDB). Defaults to `BLOK_TEST_DATABASE_URL`, else a fresh SQLite file each.
        #[arg(long)]
        db: Option<String>,
    },
    /// Execute a node or workflow locally after verifying host runtime readiness.
    Run {
        id: String,
        /// The node's input; for a workflow, its request body (`${request.body.*}`), or the whole
        /// request when every key is one of `body`, `query`, `params`, `headers`, `cookies`.
        #[arg(long, default_value = "{}")]
        input: String,
        #[arg(long)]
        run_id: Option<String>,
        /// Run it on this database (defaults to `DATABASE_URL`), journaled as a run of `blokctl
        /// serve` there: an operator's one-off sweep against the served app. Without one, on
        /// `.blok/dev.sqlite` and not journaled.
        #[arg(long)]
        db: Option<String>,
        /// The connection a node's handle uses, `handle=name` (repeatable). Each handle takes the
        /// connection of its own name by itself; an optional `sql` one only from here.
        #[arg(long, value_name = "HANDLE=NAME")]
        connect: Vec<String>,
    },
    /// Start the local Blok 3 development server (HTTP triggers, `OpenAPI`, MCP, Studio UI, SQLite persistence).
    Dev {
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(long, default_value_t = 3000)]
        port: u16,
        /// SQLite path or PostgreSQL URL (defaults to `.blok/dev.sqlite`).
        #[arg(long)]
        db: Option<String>,
        /// Use ephemeral in-memory storage instead of SQLite.
        #[arg(long)]
        memory: bool,
        /// Optional path to built `apps/studio/dist` static SPA directory.
        #[arg(long)]
        studio_dir: Option<PathBuf>,
        /// Run every language's workers in a microVM built like the production image, compiled ones
        /// built on their production build image (ADR 0026; macOS on Apple Silicon and Linux;
        /// libkrun is downloaded once).
        #[arg(long)]
        vm: bool,
        /// Run queued jobs, crons and durable retries, as `serve --workers` does. They run the
        /// workflows dev booted with: restart dev after editing a queue or cron workflow.
        #[arg(long)]
        workers: bool,
        /// Open Studio in the browser once the app listens.
        #[arg(long)]
        open: bool,
    },
    /// Open this project's Studio in the browser: joins the `blokctl dev` that runs in the folder, or
    /// starts one on a free port, which Ctrl-C stops. `studio keys` makes the keys that open the
    /// Studio of a server.
    #[command(args_conflicts_with_subcommands = true)]
    Studio {
        #[command(subcommand)]
        action: Option<StudioAction>,
        #[command(flatten)]
        start: StudioStart,
    },
    /// Start the production / serverless Blok 3 HTTP server (HS256 JWT auth, `PORT` env, `SIGTERM` graceful drain).
    Serve {
        #[arg(long, default_value = "0.0.0.0")]
        host: String,
        /// Listen port (defaults to `$PORT` env var or `8080`).
        #[arg(long)]
        port: Option<u16>,
        /// PostgreSQL or SQLite URL (defaults to `DATABASE_URL` env or `.blok/dev.sqlite`).
        #[arg(long)]
        db: Option<String>,
        /// Use ephemeral in-memory storage (stateless serverless deployments).
        #[arg(long)]
        memory: bool,
        /// HS256 JWT signing secret (defaults to `BLOK_JWT_SECRET` env; required if any route enforces auth).
        #[arg(long)]
        jwt_secret: Option<String>,
        /// Opt-in to serving Studio API / UI in production.
        #[arg(long)]
        studio: bool,
        /// Optional path to built `apps/studio/dist` static SPA directory.
        #[arg(long)]
        studio_dir: Option<PathBuf>,
        /// Enable background durable wakeup (`wait`) and `DispatchStore` queue worker polling.
        #[arg(long)]
        workers: bool,
        /// Polling interval in milliseconds for background wakeups/queue workers.
        #[arg(long, default_value_t = 1000)]
        poll_ms: u64,
        /// With `--workers`: durable runs this process executes at once (ADR 0022).
        #[arg(long, default_value_t = 32)]
        max_runs: usize,
    },
    /// BLOK's own edge for several apps on one machine: TLS by SNI, routes by host to each
    /// app's upstreams (and static folders), :80 redirected to https. The file is watched and
    /// swapped without a restart (an invalid one is refused and the current one kept); a second
    /// `blokctl edge` can start on the same ports while this one drains (SIGTERM).
    Edge {
        /// The edge's configuration (`schemas/v1/edge.schema.json`).
        #[arg(long, default_value = "edge.json")]
        config: PathBuf,
        /// Only read and check the file, print what it serves, and exit.
        #[arg(long)]
        check: bool,
    },
    /// Apply and inspect the project's SQL migrations (`migrations/NNNN_name.sql`).
    Migrate {
        #[command(subcommand)]
        action: MigrateAction,
    },
    /// Fill or wipe the dev database (`.blok/dev.sqlite`) only: `seed` runs `seeds/*.sql` in name
    /// order, `reset` deletes it and applies the migrations (and the seeds) again.
    Db {
        #[command(subcommand)]
        action: DbAction,
    },
    /// What the app's queues hold and their dead letters (`deadLetter` queues, ADR 0051): `ls`,
    /// `dead [<queue>]`, `retry <id>... | --all <queue>`.
    Queue {
        #[command(subcommand)]
        action: QueueAction,
    },
    /// Stop a run and the runs it started: it starts no more steps, undoes the finished ones and
    /// ends `cancelled`, on whichever process holds it.
    Cancel {
        /// The run's id.
        run: Option<String>,
        /// The unfinished run that holds this key, instead of an id.
        #[arg(long, conflicts_with = "run")]
        key: Option<String>,
        /// Why; kept on the run.
        #[arg(long)]
        reason: String,
        /// Leave what its finished steps did, instead of running their `undo`.
        #[arg(long)]
        no_undo: bool,
        /// PostgreSQL or SQLite URL (defaults to `DATABASE_URL` env or `.blok/dev.sqlite`).
        #[arg(long)]
        db: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Run a run that ended again, with the input it had, as a new run a worker takes.
    Rerun {
        /// The run's id.
        run: String,
        /// On the workflow version it ran, instead of the one in this folder.
        #[arg(long)]
        original: bool,
        /// A value the ended run no longer keeps, by its place: `/body/password=...` (repeatable).
        #[arg(long, value_name = "PLACE=VALUE")]
        fill: Vec<String>,
        /// The same key makes one new run, however often the command runs.
        #[arg(long)]
        key: Option<String>,
        /// Only say which steps would act again and which values are missing.
        #[arg(long)]
        dry_run: bool,
        /// PostgreSQL or SQLite URL (defaults to `DATABASE_URL` env or `.blok/dev.sqlite`).
        #[arg(long)]
        db: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// The app's streams: `ls` (each consumer group's offset and lag), `tail <stream>`,
    /// `reset <stream> <group> --earliest | --latest | --to-offset N | --to-time T` (replay or skip).
    Stream {
        #[command(subcommand)]
        action: StreamAction,
    },
    /// BLOK's S3-compatible object storage: `serve` the API, `replica` on other hosts,
    /// `buckets`, `keys`, `scrub`, `backup` and `restore`.
    #[cfg(unix)]
    Objects {
        #[command(subcommand)]
        action: commands::objects::ObjectsAction,
    },
    /// Compile the polyglot workers (Go, Rust, Swift, Java, Kotlin, C#, Dart) into `.blok/build/` without serving.
    Build {
        /// Only these languages (`go`, `runtime.java`, ...; comma-separated). Default: every language with handlers.
        #[arg(long = "lang", value_delimiter = ',')]
        langs: Vec<String>,
        /// Also copy each worker's run-time files to `<DIR>/.blok/build/<lang>/` (container build stages).
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Third-party packages of handlers in compiled and other languages (Go, Rust, Ruby, PHP, Java, ...): a
    /// node lists them in its contract's `uses.packages`, the locks live in `locks/<lang>/`.
    Deps {
        #[command(subcommand)]
        action: DepsAction,
    },
    /// Generate serverless scale-to-zero deployment files (`keda`, `cloudrun`, `fly`, `aws-lambda`, `azure`).
    Deploy {
        #[command(subcommand)]
        action: DeployAction,
    },
    /// BLOK Cloud host agent (`agent enroll` with the token on stdin, `agent run`): keeps this machine's config and runs its instances, edge and mesh.
    #[cfg(unix)]
    Agent {
        #[command(subcommand)]
        action: blok_agent::cli::AgentAction,
    },
    /// BLOK Cloud: deploy this project to a live URL. `blokctl cloud login` first: the panel builds and releases it under your account. Only an install's operator uses `--direct`, with `az login` and the profile `~/.blokcloud/<BLOK_CLOUD_PROFILE>.secret.json`.
    Cloud {
        #[command(subcommand)]
        action: CloudAction,
    },
    /// Bring workflows of another tool into this project.
    Import {
        #[command(subcommand)]
        source: ImportSource,
    },
    /// Manage opt-in modular observability packages (`metrics`, `logging`, `tracing`, `alerting`, `dashboards`, `stack`).
    #[command(alias = "observability")]
    Obs {
        #[command(subcommand)]
        action: ObsAction,
    },
    /// Live terminal monitor connected to a running Blok server (`/__blok/metrics`, `/__blok/runs`, `/metrics`).
    Monitor {
        /// Base URL of the running Blok server (local or cloud).
        #[arg(long, default_value = "http://127.0.0.1:3000")]
        host: String,
        /// Optional bearer token for authenticated remote servers.
        #[arg(long)]
        token: Option<String>,
        /// Refresh interval in seconds.
        #[arg(long, default_value_t = 2)]
        interval: u64,
        /// Print a single snapshot and exit (useful in scripts/CI).
        #[arg(long)]
        once: bool,
    },
    /// Let an AI agent build this project without a terminal: an MCP server on stdin and stdout that
    /// finds ready nodes, writes workflows in a draft, checks and tests them and reads failed runs.
    /// A person brings a draft into the project with `blokctl mcp apply`.
    Mcp {
        #[command(subcommand)]
        action: Option<McpAction>,
        /// The app whose runs the agent may read: a `blokctl dev` or a published app, whose token
        /// (scope `blok:studio`) goes in `BLOK_STUDIO_TOKEN`.
        #[arg(long, default_value = "http://127.0.0.1:3000")]
        app: String,
        /// Also let the agent write the code of nodes, which its tests then run on this machine
        /// with your rights.
        #[arg(long)]
        allow_code: bool,
    },
    /// Write the generated reference of the BLOK repository: `schemas/v1/*.schema.json` and
    /// `docs/reference/*.md` (this command reference from the CLI itself, one page per schema).
    #[command(hide = true)]
    Reference {
        /// The repository's root, holding `schemas/` and `docs/` (default: `--cwd`).
        #[arg(long)]
        out: Option<PathBuf>,
        /// Write nothing; fail when a committed file differs from what this would write.
        #[arg(long)]
        check: bool,
    },
}

/// `blokctl upgrade` flags (the whole project; see `commands::upgrade`).
#[derive(Debug, Clone, clap::Args)]
#[allow(clippy::struct_excessive_bools)]
pub struct UpgradeArgs {
    /// Show what would change (and the notes of the newer release); write nothing.
    #[arg(long)]
    pub check: bool,
    /// Upgrade the project with this blokctl; do not look for a newer one.
    #[arg(long)]
    pub no_self: bool,
    /// The release to install (e.g. `3.0.0-beta.9`); default: the newest.
    #[arg(long)]
    pub to: Option<String>,
    /// The BLOK version the project is on, when blok.json has no `"blok"` yet.
    #[arg(long)]
    pub from: Option<String>,
    /// Leave catalog connectors as they are.
    #[arg(long)]
    pub skip_connectors: bool,
    /// Catalog folder or git URL for the connectors (default: `BLOK_CATALOG`, else the official one).
    #[arg(long)]
    pub catalog: Option<String>,
    /// The Postgres server the check describes `queries/*.sql` on, as `blokctl check --db`: for
    /// an app whose migrations or queries run only on Postgres.
    #[arg(long, value_name = "POSTGRES_URL")]
    pub db: Option<String>,
}

impl From<UpgradeArgs> for UpgradeOptions {
    fn from(a: UpgradeArgs) -> Self {
        Self {
            check: a.check,
            no_self: a.no_self,
            to: a.to,
            from: a.from,
            skip_connectors: a.skip_connectors,
            catalog: a.catalog,
            db: a.db,
        }
    }
}

/// `blokctl deps` actions.
#[derive(Debug, Subcommand)]
pub enum DepsAction {
    /// Add `<package>[@version]` to a node's `uses.packages` (newest version when none is given)
    /// and lock its language.
    Add {
        /// The node's id (`orders/charge@1`).
        node: String,
        /// The package with the ecosystem's own name: `github.com/google/uuid@1.6.0`, `uuid@1.11`.
        package: String,
    },
    /// Resolve every language's packages with its own tool and write `locks/<lang>/`.
    Lock {
        /// Only these languages (`go`, `rust`, ...; comma-separated).
        #[arg(long = "lang", value_delimiter = ',')]
        langs: Vec<String>,
    },
    /// List the packages per language, the nodes that use them and whether the lock is current.
    Ls,
}

#[derive(Debug, Subcommand)]
pub enum DbAction {
    /// Apply pending migrations, then run every `seeds/*.sql` file in name order, each in one
    /// transaction.
    Seed,
    /// Delete `.blok/dev.sqlite` (runs, queues and app tables), recreate it with the migrations,
    /// then run the seeds.
    Reset {
        /// Leave the recreated database empty.
        #[arg(long)]
        no_seed: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum QueueAction {
    /// Each queue's ready, delayed, running and dead jobs, and the age of the oldest ready one.
    Ls {
        /// PostgreSQL or SQLite URL (defaults to `DATABASE_URL` env or `.blok/dev.sqlite`).
        #[arg(long)]
        db: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// The newest dead letters, of one queue or of all, with why each died.
    Dead {
        queue: Option<String>,
        #[arg(long, default_value_t = commands::queue::DEAD_LIMIT)]
        limit: u32,
        /// PostgreSQL or SQLite URL (defaults to `DATABASE_URL` env or `.blok/dev.sqlite`).
        #[arg(long)]
        db: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Put dead letters back on their queue as new jobs (attempts 0, due now).
    Retry {
        ids: Vec<String>,
        /// Every dead letter of this queue.
        #[arg(long)]
        all: Option<String>,
        /// PostgreSQL or SQLite URL (defaults to `DATABASE_URL` env or `.blok/dev.sqlite`).
        #[arg(long)]
        db: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum StudioAction {
    /// Studio of a deployed app in a process of its own, from the app's image: it reads the app's
    /// database, and what somebody does in it is done by the app's `serve --workers`. It asks for a
    /// key (`studio keys add`).
    Serve {
        /// Where to listen. Any address but this machine's own needs a key to exist.
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        /// Listen port (defaults to `$PORT` env var or `4000`).
        #[arg(long)]
        port: Option<u16>,
        /// The app's PostgreSQL or SQLite URL (defaults to `DATABASE_URL` env or `.blok/dev.sqlite`).
        #[arg(long)]
        db: Option<String>,
        /// The app's address (defaults to `BLOK_APP_URL` env): an action then wakes an app that
        /// sleeps when nobody visits it.
        #[arg(long)]
        app: Option<String>,
        /// Studio of every project of this panel (BLOK Cloud), each at `/<project id>/` with a
        /// ticket the panel gives. It needs no project folder and no database of its own; set
        /// `BLOK_STUDIO_TICKETS_SECRET` to the secret the panel knows it by.
        #[arg(long, conflicts_with_all = ["db", "app"])]
        tickets: Option<String>,
        /// Optional path to built `apps/studio/dist` static SPA directory.
        #[arg(long)]
        studio_dir: Option<PathBuf>,
    },
    /// The keys that open the Studio of a server (`blokctl studio serve`), kept in the app's
    /// database.
    Keys {
        #[command(subcommand)]
        action: StudioKeyAction,
    },
}

#[derive(Debug, Subcommand)]
pub enum StudioKeyAction {
    /// Make a key. It is printed once and kept only as a hash.
    Add {
        /// Who uses it: what the record of actions says.
        #[arg(long)]
        name: String,
        /// What it may do: `see`, `seeValues` (the data of the runs), `operate`, `edit`, and
        /// `seeTables` (the rows of the app's tables), which no key has unless you name it. Only a
        /// key with the first four manages keys in Studio.
        #[arg(
            long,
            value_delimiter = ',',
            default_value = "see,seeValues,operate,edit"
        )]
        can: Vec<String>,
        /// How long it lasts, such as `30d` or `12h`, or `never`.
        #[arg(long, default_value = blok_engine::studio_access::USUAL_LIFE)]
        expires: String,
        /// PostgreSQL or SQLite URL (defaults to `DATABASE_URL` env or `.blok/dev.sqlite`).
        #[arg(long)]
        db: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Every key: what it may do, until when, and when it was last used.
    Ls {
        /// PostgreSQL or SQLite URL (defaults to `DATABASE_URL` env or `.blok/dev.sqlite`).
        #[arg(long)]
        db: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Cancel a key. It stops at once, with every browser signed in with it.
    Rm {
        id: String,
        /// PostgreSQL or SQLite URL (defaults to `DATABASE_URL` env or `.blok/dev.sqlite`).
        #[arg(long)]
        db: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum StreamAction {
    /// Each stream's partitions, records and bytes, and each consumer group's offset, lag,
    /// holder and failing record per partition.
    Ls {
        /// PostgreSQL or SQLite URL (defaults to `DATABASE_URL` env or `.blok/dev.sqlite`).
        #[arg(long)]
        db: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// The newest records of a stream, oldest first.
    Tail {
        stream: String,
        /// Only this partition.
        #[arg(long)]
        partition: Option<u32>,
        #[arg(long, default_value_t = commands::stream::TAIL_LIMIT)]
        limit: u32,
        /// PostgreSQL or SQLite URL (defaults to `DATABASE_URL` env or `.blok/dev.sqlite`).
        #[arg(long)]
        db: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Move a consumer group: replay from the oldest record kept, an offset or a time, or skip
    /// to the end (a record that keeps failing is skipped with `--to-offset <its offset + 1>`).
    Reset {
        stream: String,
        group: String,
        /// Every record kept runs again.
        #[arg(long)]
        earliest: bool,
        /// Skip every record there is: only those appended from now on run.
        #[arg(long)]
        latest: bool,
        /// The first offset to run (in each partition reset).
        #[arg(long = "to-offset")]
        to_offset: Option<u64>,
        /// The first record appended at or after this RFC 3339 time.
        #[arg(long = "to-time")]
        to_time: Option<String>,
        /// Only this partition.
        #[arg(long)]
        partition: Option<u32>,
        /// PostgreSQL or SQLite URL (defaults to `DATABASE_URL` env or `.blok/dev.sqlite`).
        #[arg(long)]
        db: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum MigrateAction {
    /// List each migration: applied, pending, or changed since it was applied.
    Status {
        /// PostgreSQL or SQLite URL (defaults to `DATABASE_URL` env or `.blok/dev.sqlite`).
        #[arg(long)]
        db: Option<String>,
    },
    /// Apply the pending migrations in name order, each in its own transaction.
    Up {
        /// PostgreSQL or SQLite URL (defaults to `DATABASE_URL` env or `.blok/dev.sqlite`).
        #[arg(long)]
        db: Option<String>,
    },
    /// Create `migrations/NNNN_<name>.sql` with the next number.
    New { name: String },
}

#[derive(Debug, Subcommand)]
pub enum ImportSource {
    /// Exported n8n workflows (`.json`) as BLOK workflows: a ready Node or a small handler for each
    /// node, and a report with what is missing, what to review and the connections to create.
    N8n {
        /// The files n8n downloaded, or folders of them. Give together the ones that call each other.
        #[arg(required = true)]
        files: Vec<PathBuf>,
        /// A catalog folder or git URL for the ready Nodes.
        #[arg(long)]
        from: Option<String>,
        /// Print the report as JSON.
        #[arg(long)]
        json: bool,
        /// Write again a workflow that was imported before, over your changes.
        #[arg(long)]
        force: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum ObsAction {
    /// The observability modules and which of them the project has.
    List,
    /// Add a module to `blok.json` and write its files.
    Add {
        /// Module id: `metrics`, `logging`, `tracing`, `alerting`, `dashboards`, or `stack`.
        module: String,
        /// Tier for `stack` (`lite`: Prometheus+Grafana, `full`: +Loki+Tempo+Alerts).
        #[arg(long, default_value = "lite")]
        tier: String,
        /// Optional OTLP/HTTP collector endpoint (for `tracing`).
        #[arg(long)]
        otlp_endpoint: Option<String>,
        /// App port scraped by Prometheus (for `stack`).
        #[arg(long, default_value_t = 3000)]
        port: u16,
        /// Which backend the module writes for. `metrics`: `prometheus` (the default: something
        /// scrapes `/metrics`) or `blok` (the app keeps its own series in `.blok/observability`,
        /// read by Studio and BLOK's alert rules). `logging`: `stderr` (the default) or `blok`
        /// (the app also keeps and indexes its lines, searched in Studio). `alerting`: `prometheus` (the default:
        /// observability/alerts/*.yml for a Prometheus server) or `blok` (alerts/rules.json,
        /// evaluated by `blokctl serve --workers` and delivered by workflows/alerts/notify@1 through the
        /// mail, notifications and webhooks blocks). `dashboards`: `grafana` (the default: Grafana
        /// JSON under `observability/grafana/`) or `blok` (`dashboards/blok-overview.json`, drawn
        /// by Studio without Grafana).
        #[arg(long)]
        backend: Option<String>,
        /// With `--backend blok` on `alerting`: where alerts go, `mail:<address>`,
        /// `notifications:<user id>` or `webhooks:<https url>` (repeatable); the blocks they need
        /// are ejected.
        #[arg(long)]
        notify: Vec<String>,
    },
    /// Convert a Grafana dashboard JSON into a BLOK dashboard Studio draws (`dashboards/<name>.json`).
    ///
    /// Panels (timeseries, graph, stat, singlestat, gauge, table, bargauge, barchart, logs, text),
    /// `PromQL` targets and legends, grid positions, units, decimals and thresholds, rows (collapsed
    /// ones too) and query/custom/interval variables convert; `$__rate_interval` and `$__interval`
    /// become a fixed 5m and datasources are dropped. Any other panel becomes a text placeholder,
    /// listed in the warnings.
    ImportGrafana {
        /// The Grafana dashboard JSON (a file exported from Grafana, or its API's `{ "dashboard" }`).
        file: PathBuf,
        /// Where to write it, from the project root (default `dashboards/<title in kebab case>.json`).
        #[arg(long)]
        out: Option<String>,
        /// Replace the file if it exists.
        #[arg(long)]
        force: bool,
    },
    /// Take a module out of `blok.json` and remove its generated files.
    Remove {
        /// The module to remove.
        module: String,
    },
    /// The active modules and their configured endpoints.
    Status,
}

#[derive(Debug, Subcommand)]
pub enum DeployAction {
    /// Generate a minimal runtime-aware `Dockerfile` and scale-to-zero serverless manifests.
    Init {
        /// Deployment target: `keda`, `cloudrun`, `fly`, `aws-lambda`, `azure` (Azure Container Apps ARM body for `az rest`), `compose` (Docker Compose), or `systemd` (a machine of your own).
        #[arg(long, default_value = "keda")]
        target: String,
        /// Container image reference (e.g. `ghcr.io/org/app:latest`).
        #[arg(long)]
        image: Option<String>,
        /// Base `blokctl` binary image (defaults to `ghcr.io/well-prado/blokctl:<this blokctl's version>`).
        #[arg(long)]
        base_image: Option<String>,
        /// Public host domain for the KEDA HTTP Add-on's `InterceptorRoute`, and for `--studio`.
        #[arg(long)]
        domain: Option<String>,
        /// Also write what runs Studio beside the app, in a process of its own that sleeps or is off
        /// until you want it (`blokctl studio serve`).
        #[arg(long)]
        studio: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum CloudAction {
    /// Build the image in ACR, give the app its database, and create or update its container app.
    Deploy {
        /// `hibernate`: scales to zero and wakes on a request in about 3 s. `always-on`: one replica stays up.
        #[arg(long, value_enum, default_value = "hibernate")]
        tier: Tier,
        /// Where a new project runs, one of the panel's regions (default: the panel's own). A project
        /// that exists stays in its region.
        #[arg(long)]
        region: Option<String>,
        /// The team a new project goes to, by name or id (default: your personal one). With it, a project of
        /// this name in another team is left alone.
        #[arg(long)]
        team: Option<String>,
        /// Container app name (defaults to the slug of `blok.json` `name`).
        #[arg(long)]
        name: Option<String>,
        /// Base `blokctl` image, passed to the Dockerfile as `BLOKCTL_IMAGE`.
        #[arg(long)]
        base_image: Option<String>,
        /// Build with the local Docker and push, instead of ACR Tasks.
        #[arg(long)]
        local_docker: bool,
        /// The app's connections in BLOK Cloud, shaped like `.blok/connections.secret.json` (default: `.blok/connections.cloud.secret.json` when present). Sent as one ACA secret.
        #[arg(long)]
        connections: Option<PathBuf>,
        /// A plain environment variable, `NAME=VALUE` (repeatable; secrets go in `--connections`).
        #[arg(long = "env", value_name = "NAME=VALUE")]
        env: Vec<String>,
        /// The database of an app that has none, where a deploy stops before it makes anything and lists the
        /// choices (`blokctl cloud databases`). An app that has one keeps it.
        #[arg(long, value_enum, conflicts_with = "direct")]
        database: Option<DatabaseKind>,
        /// The connected account that makes the database, when you have several of that kind.
        #[arg(long, value_name = "ID", requires = "database")]
        database_account: Option<String>,
        /// Deploy with your own `az login` and install profile, outside the panel (v0).
        #[arg(long)]
        direct: bool,
    },
    /// Sign the CLI in to a BLOK Cloud panel (opens the browser to approve a code, like `vercel login`); deploys then go through your account.
    Login {
        /// The panel's address, e.g. `https://cloud.example.com` (else `BLOK_CLOUD_URL`, else the last one used).
        #[arg(long)]
        url: Option<String>,
        /// Print the approval link instead of opening the browser.
        #[arg(long)]
        no_browser: bool,
    },
    /// Sign the CLI out of BLOK Cloud (ends the session in the panel too).
    Logout,
    /// Print who the CLI is signed in as, and to which panel.
    Whoami,
    /// Run one command against the published app, with its image, secrets and variables
    /// (`blokctl cloud run forge -- blokctl migrate status`); allowed: blokctl migrate, run,
    /// connection, check, doctor and openapi. Needs `blokctl cloud login` (or `BLOK_CLOUD_TOKEN`).
    Run {
        /// The project's name in the panel (defaults to the slug of `blok.json` `name`).
        name: Option<String>,
        /// The command, after `--`.
        #[arg(last = true, required = true)]
        argv: Vec<String>,
    },
    /// The project's own domains, like `vercel domains`: `add` prints the DNS records to create
    /// (a CNAME, or an A record for some root domains, and a TXT), the panel checks them every few
    /// minutes and issues the HTTPS certificate by itself. Any plan takes one, and a visit to it
    /// wakes an app that sleeps. A root domain (`example.com`) opens the app when its DNS is at
    /// Cloudflare; anywhere else it sends visitors to its `www`, which is added with it (`ls` shows
    /// the records of both). Needs `blokctl cloud login`.
    Domains {
        #[command(subcommand)]
        action: Option<DomainsAction>,
        /// The project's name in the panel (defaults to the slug of `blok.json` `name`).
        #[arg(long, global = true)]
        name: Option<String>,
    },
    /// Machines you own that run BLOK apps (the `hosts` provider): `add` has the control plane
    /// install Podman, `WireGuard`, nftables, Caddy and `blokctl agent` over SSH; `ls`, `drain`, `rm`.
    /// Needs `blokctl cloud login` (or `BLOK_CLOUD_TOKEN`).
    Hosts {
        #[command(subcommand)]
        action: HostsAction,
    },
    /// Instance bounds of an app on hosts: the control plane adds an instance when the mean
    /// requests in flight per instance passes the target by 20 %, removes one below half of it.
    Scale(ScaleArgs),
    /// BLOK Cloud hosting itself (CLOUD-56): runs the control-plane folder locally on `--db`,
    /// installs the first host through it, deploys the control plane there from `--image`, waits
    /// until it is healthy, then stops the local one (the host resumes its runs).
    Bootstrap(BootstrapArgs),
    /// Check that this folder is a BLOK app, the only kind BLOK Cloud deploys: blok.json names its
    /// BLOK 3 release (`"blok": "3.x.y"`), the app and a runtime; it serves a workflow; and its own
    /// Dockerfile, if any, builds on the BLOK base image and starts `blokctl serve` (ADR 0039).
    Verify {
        /// Print the verdict as JSON.
        #[arg(long)]
        json: bool,
    },
    /// The panel's API: `ls`, `deploys`, `rollback`, `promote`, `env`, `vars`, `backups`, `open`
    /// (each with `--json`). Needs `blokctl cloud login` (or `BLOK_CLOUD_TOKEN`).
    #[command(flatten)]
    Manage(crate::commands::cloud_manage::ManageAction),
    /// Print the app's console logs.
    Logs {
        /// Keep streaming new lines.
        #[arg(short, long)]
        follow: bool,
        /// The project's name in the panel (defaults to the slug of `blok.json` `name`).
        #[arg(long)]
        name: Option<String>,
        /// Read them with your own `az login` and install profile, outside the panel (v0).
        #[arg(long)]
        direct: bool,
    },
}

/// `blokctl cloud scale`.
#[derive(Debug, Clone, clap::Args)]
pub struct ScaleArgs {
    /// The hosts app's name.
    pub app: String,
    #[arg(long)]
    pub min: u32,
    #[arg(long)]
    pub max: u32,
    /// Requests in flight per instance to aim at (the control plane's default is 20).
    #[arg(long)]
    pub target_inflight: Option<f64>,
    #[arg(long)]
    pub json: bool,
}

/// `blokctl cloud bootstrap`.
#[derive(Debug, Clone, clap::Args)]
pub struct BootstrapArgs {
    /// The control plane's Postgres database (else `DATABASE_URL`).
    #[arg(long)]
    pub db: Option<String>,
    /// The first host, `user@address` (user `root` when left out).
    #[arg(long)]
    pub host: String,
    #[arg(long, default_value_t = 22)]
    pub ssh_port: u16,
    /// The SSH private key that reaches the host.
    #[arg(long)]
    pub ssh_key: PathBuf,
    /// The control-plane folder (well-prado/blok-cloud `control-plane/`).
    #[arg(long)]
    pub control_plane: PathBuf,
    /// The control plane's image.
    #[arg(long, default_value = crate::commands::cloud_bootstrap::DEFAULT_IMAGE)]
    pub image: String,
    /// A new install: the email of its owner, whose account is made (password from
    /// `BLOK_CLOUD_OWNER_PASSWORD`, else a random one printed once). On a database in use, with
    /// that password, who signs in.
    #[arg(long)]
    pub email: Option<String>,
    /// On a database in use: an operator API token (`bkc_...`) of it (else `BLOK_CLOUD_TOKEN`).
    #[arg(long)]
    pub token: Option<String>,
    /// The name of the hosts app the control plane becomes.
    #[arg(long, default_value = crate::commands::cloud_bootstrap::DEFAULT_APP)]
    pub app: String,
}

#[derive(Debug, Subcommand)]
pub enum HostsAction {
    /// Add a host: the control plane pins its SSH host key and installs it.
    Add {
        name: String,
        /// Its public IP address (or DNS name).
        #[arg(long)]
        address: String,
        #[arg(long, default_value = "root")]
        ssh_user: String,
        #[arg(long, default_value_t = 22)]
        ssh_port: u16,
        /// The SSH private key that reaches it (default `~/.ssh/id_ed25519` when present).
        #[arg(long)]
        ssh_key: Option<PathBuf>,
        /// Send no SSH key: print one command to paste on the machine, whose SSH then need not be
        /// open to the control plane.
        #[arg(long, conflicts_with = "ssh_key")]
        no_ssh: bool,
        /// `edge`, `worker`, `builder`, comma separated (default: all three).
        #[arg(long, value_delimiter = ',')]
        roles: Vec<String>,
        /// The team that owns it.
        #[arg(long)]
        team: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// List the hosts and their state.
    Ls {
        #[arg(long)]
        json: bool,
    },
    /// Stop placing instances on the host and move its instances away.
    Drain {
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// Reboot a host whose update waits for it, such as a new kernel: its instances move away first, and
    /// a team's hosts go one at a time.
    Reboot {
        /// The host's id.
        #[arg(required_unless_present = "waiting")]
        id: Option<String>,
        /// Every ready host that waits for a reboot.
        #[arg(long, conflicts_with_all = ["id", "cancel"])]
        waiting: bool,
        /// Reboot even if no other host can take its apps: they stop until it is back.
        #[arg(long, conflicts_with = "cancel")]
        allow_downtime: bool,
        /// Call off a reboot that has not begun.
        #[arg(long)]
        cancel: bool,
        #[arg(long)]
        json: bool,
    },
    /// Remove the host (revokes its agent).
    #[command(alias = "remove")]
    Rm {
        id: String,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum DomainsAction {
    /// List the project's domains, with the records of those not live yet (the default).
    Ls,
    /// Add a domain (`app.example.com`, or a root domain such as `example.com`) and print its DNS records.
    Add { host: String },
    /// Check the domain's DNS records now (the panel also checks them every few minutes).
    Verify {
        host: String,
        /// Follow it until it is live with HTTPS, or until its records need a fix.
        #[arg(long)]
        wait: bool,
    },
    /// Remove the domain from the app and delete its certificate.
    #[command(alias = "remove")]
    Rm { host: String },
}

#[derive(Debug, Subcommand)]
pub enum NewTarget {
    /// Create a contract + executable handler (`.mjs`, `.ts`, or `.py`).
    Node {
        id: String,
        #[arg(long, default_value = "runtime.nodejs")]
        runtime: String,
    },
    /// Create a typed HTTP workflow wired to `.blok/project-workflow.schema.json`.
    Workflow {
        name: String,
        #[arg(long, default_value = "POST")]
        method: String,
        #[arg(long)]
        path: Option<String>,
        #[arg(long, default_value = "demo/greet@1")]
        node: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum BlueprintsAction {
    /// The official blueprints, or a catalog's with `--from`.
    List {
        #[arg(long)]
        from: Option<String>,
    },
    /// What a blueprint makes: blocks, resources, page app, observability, deploy.
    Show {
        name: String,
        #[arg(long)]
        from: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum BlocksAction {
    /// The official ejectable blocks (`@blok/auth`, `@blok/billing`, ...).
    List,
}

#[derive(Debug, Subcommand)]
pub enum RuntimeAction {
    /// Every pluggable runtime and whether this machine has its toolchain.
    List,
    /// Enable a runtime in `blok.json`, after checking its toolchain on this machine.
    Add {
        /// Runtime id or alias (`go`, `runtime.python3`, ...).
        runtime: String,
        /// Enable it even when its toolchain is missing here.
        #[arg(long)]
        allow_missing: bool,
        /// Optional gRPC sidecar endpoint URL (e.g. `http://127.0.0.1:9001`).
        #[arg(long)]
        endpoint: Option<String>,
        /// Optional gRPC sidecar port on `127.0.0.1`.
        #[arg(long)]
        port: Option<u16>,
    },
    /// Disable a runtime in `blok.json`.
    Remove {
        /// Runtime id or alias.
        runtime: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum CatalogAction {
    /// Connectors whose name, keywords, description or nodes hold every word.
    Search {
        words: Vec<String>,
        /// A catalog folder or git URL (default: `BLOK_CATALOG`, else the official catalog).
        #[arg(long)]
        from: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum NodeAction {
    /// Catalog nodes (published alone or in a connector) whose id, keywords or contract hold
    /// every word, best first.
    Search {
        words: Vec<String>,
        /// A catalog folder or git URL (default: `BLOK_CATALOG`, else the official catalog).
        #[arg(long)]
        from: Option<String>,
        /// One JSON array, for an agent: id, version, source, description, effects, errors, add.
        #[arg(long)]
        json: bool,
    },
    /// Eject one catalog node, `<family>/<name>@<major>`, into `nodes/v<major>/<family>/<name>/`.
    Add {
        id: String,
        /// The version the catalog must have (default: the one it has).
        #[arg(long)]
        version: Option<String>,
        #[arg(long)]
        from: Option<String>,
        #[arg(long)]
        force: bool,
    },
    /// Bring in the catalog's version of a node added with `node add`, keeping the app's edits.
    Upgrade {
        id: String,
        #[arg(long)]
        version: Option<String>,
        #[arg(long)]
        from: Option<String>,
    },
    /// Remove a node added with `node add` (files the app edited are kept without --force).
    Remove {
        id: String,
        #[arg(long)]
        force: bool,
    },
    /// Copy one of the app's nodes into a catalog folder as its own pack, after checking it is
    /// closed, tested and self-contained; updates the catalog's `index.json` and `NODES.md`.
    Publish {
        id: String,
        /// The catalog folder (a checkout of the catalog repository).
        #[arg(long)]
        to: PathBuf,
        /// Default: the published version with its patch bumped, else `<major>.0.0`.
        #[arg(long)]
        version: Option<String>,
        /// Search words, comma separated.
        #[arg(long, value_delimiter = ',')]
        keywords: Vec<String>,
        /// The CHANGELOG line for this version.
        #[arg(long)]
        message: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum BlockAddTarget {
    /// An official block (`@blok/auth`, ...): its nodes, workflows and migrations, pinned in
    /// `blok.lock`.
    Block {
        /// The block's name (`@blok/auth`).
        name: String,
        /// The storage adapter its nodes use: `memory`, `sql` (the project database) or, where
        /// the block has it, `drizzle`.
        #[arg(long = "db", default_value = "memory")]
        adapter: String,
        /// Optional parts of the block, e.g. `--with code,magic-link,api-keys,totp,oidc,social,passkeys,provider` for @blok/auth (`tenants`, not with `provider` or `social`: users of its own for each shop or reseller).
        #[arg(long = "with", value_delimiter = ',')]
        with: Vec<String>,
        /// The access rule of blok.json for the block's routes that name none, in a project that
        /// has access rules.
        #[arg(long)]
        access: Option<String>,
        /// Overwrite files that already exist.
        #[arg(long)]
        force: bool,
    },
    /// A catalog connector, `name` or `name@version`.
    Connector {
        /// The connector, `name` or `name@version`.
        spec: String,
        /// A catalog folder or git URL instead of the official catalog.
        #[arg(long)]
        from: Option<String>,
        /// Overwrite files that already exist.
        #[arg(long)]
        force: bool,
    },
    /// A catalog recipe, `name` or `name@version`: its workflows, queries and migrations, plus
    /// the blocks and connectors it needs.
    Recipe {
        spec: String,
        #[arg(long)]
        from: Option<String>,
        /// The access rule of blok.json for its routes that name none, in a project that has
        /// access rules.
        #[arg(long)]
        access: Option<String>,
        #[arg(long)]
        force: bool,
    },
    /// A page app's client: `client/` (React, Vite and the BLOK Inertia plugin, building into
    /// `public/`) and a home page at `/`.
    Spa {
        #[arg(long)]
        force: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum BlockTarget {
    /// Upgrade one ejected block, 3-way merging the app's edits.
    Block {
        /// The block's name (`@blok/auth`).
        name: String,
    },
    /// Upgrade one connector, 3-way merging the app's edits.
    Connector {
        /// The connector, `name` or `name@version`.
        spec: String,
        /// A catalog folder or git URL instead of the official catalog.
        #[arg(long)]
        from: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum BlockRemoveTarget {
    /// Remove an ejected block; files the app edited are kept without `--force`.
    Block {
        /// The block's name (`@blok/auth`).
        name: String,
        /// Remove files the app edited too.
        #[arg(long)]
        force: bool,
    },
    /// Remove a connector; files the app edited are kept without `--force`.
    Connector {
        /// The connector's name.
        name: String,
        /// Remove files the app edited too.
        #[arg(long)]
        force: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum ConnectionAction {
    /// Store a connection in `.blok/connections.secret.json` (gitignored).
    Add {
        /// The provider (`stripe`, `slack`, `sql`, ...).
        provider: String,
        /// The connection's name, which a step's `connect` or a node's handle refers to.
        #[arg(long)]
        name: String,
        /// One field, `key=value`; repeat for more.
        #[arg(long = "field")]
        fields: Vec<String>,
    },
    /// The stored connections, without their values.
    List,
    /// Delete a stored connection.
    Remove {
        /// The connection's name.
        name: String,
    },
    /// Seals `.blok/connections.secret.json` with a key kept out of the project (BLOK-7):
    /// `BLOK_SECRETS_KEY`, else a new key file in `~/.blok/keys/`. Later saves stay sealed.
    Seal,
    /// Writes `.blok/connections.secret.json` back as plain JSON and forgets nothing else.
    Unseal,
    /// Connects an account declared in blok.json `"connections"."accounts"`: opens the provider's
    /// sign-in and waits. BLOK renews its token from then on. An account of the app itself
    /// (`client_credentials`, `jwt_bearer`) is connected at once.
    Connect {
        /// The account's name, which a step's `connect` refers to.
        name: String,
        /// A catalog connector the account is for: writes its entry in blok.json, with the scopes
        /// of the Nodes the app uses; repeat for connectors that share the account.
        #[arg(long = "connector")]
        connectors: Vec<String>,
        /// The connection with the OAuth client's `clientId` and `clientSecret` (default
        /// `<provider>-app`); with `--connector`.
        #[arg(long)]
        client: Option<String>,
        /// With `--connector`: `authorization_code` (default), `client_credentials` or
        /// `jwt_bearer`.
        #[arg(long)]
        grant: Option<String>,
        /// The published app's address (`https://app.example.com`), when the person comes back to
        /// it instead of to this machine; with its database in `--db`.
        #[arg(long)]
        url: Option<String>,
        /// The port on this machine the person comes back to: `blokctl dev`'s, or free.
        #[arg(long, default_value_t = 3000)]
        port: u16,
        /// The catalog to read (`--connector`): a folder or a git URL.
        #[arg(long)]
        from: Option<String>,
        /// PostgreSQL or SQLite URL (defaults to `DATABASE_URL` env or `.blok/dev.sqlite`).
        #[arg(long)]
        db: Option<String>,
        /// Who connects it, for the audit (default `cli:$USER`).
        #[arg(long)]
        by: Option<String>,
        /// Print the sign-in address without opening the browser.
        #[arg(long)]
        no_open: bool,
        /// Only write the account in blok.json (`--connector`); somebody signs in later, here or
        /// in Studio.
        #[arg(long, requires = "connectors")]
        no_sign_in: bool,
    },
    /// Disconnects an account: its tokens are wiped, its audit stays.
    Disconnect {
        /// The account's name.
        name: String,
        /// PostgreSQL or SQLite URL (defaults to `DATABASE_URL` env or `.blok/dev.sqlite`).
        #[arg(long)]
        db: Option<String>,
        /// Who disconnects it, for the audit (default `cli:$USER`).
        #[arg(long)]
        by: Option<String>,
    },
    /// Every connection and account and its state (`ok`, `reconnect`, ...), never a value.
    Status {
        /// One JSON array for scripts.
        #[arg(long)]
        json: bool,
        /// PostgreSQL or SQLite URL (defaults to `DATABASE_URL` env or `.blok/dev.sqlite`).
        #[arg(long)]
        db: Option<String>,
    },
    /// After a change of `BLOK_SECRETS_KEY`: seals again, under it, every connection and account
    /// sealed under a key of `BLOK_SECRETS_PREVIOUS_KEYS`.
    Rekey {
        /// PostgreSQL or SQLite URL (defaults to `DATABASE_URL` env or `.blok/dev.sqlite`).
        #[arg(long)]
        db: Option<String>,
        /// Who does it, for the audit (default `cli:$USER`).
        #[arg(long)]
        by: Option<String>,
    },
    /// `db` connection store (CLOUD-21): writes version n+1 of a connection `active`, sealed under
    /// `BLOK_SECRETS_KEY`; the version before stays `retiring` for `--grace`, then `retired`.
    /// Running replicas pick it up within their cache age, without a restart.
    Rotate {
        /// The connection's name.
        name: String,
        /// A JSON file of its fields (`{"apiKey": ".."}`), or `-` for stdin.
        #[arg(long)]
        from: String,
        /// How long the version before stays `retiring` (default 24h).
        #[arg(long)]
        grace: Option<String>,
        /// PostgreSQL or SQLite URL (defaults to `DATABASE_URL` env or `.blok/dev.sqlite`).
        #[arg(long)]
        db: Option<String>,
        /// Who rotates, for the audit (default `cli:$USER`).
        #[arg(long)]
        by: Option<String>,
    },
    /// `db` connection store: every version of a connection, its state, and whether it is served.
    Versions {
        /// The connection's name.
        name: String,
        /// PostgreSQL or SQLite URL (defaults to `DATABASE_URL` env or `.blok/dev.sqlite`).
        #[arg(long)]
        db: Option<String>,
    },
    /// `db` connection store: wipes the ciphertext of a version that is not active (the row and its
    /// audit stay).
    Destroy {
        /// The connection's name.
        name: String,
        /// The version to destroy (not the active one).
        #[arg(long)]
        version: i64,
        /// PostgreSQL or SQLite URL (defaults to `DATABASE_URL` env or `.blok/dev.sqlite`).
        #[arg(long)]
        db: Option<String>,
        /// Who destroys it, for the audit (default `cli:$USER`).
        #[arg(long)]
        by: Option<String>,
    },
    /// `db` connection store: the audited writes and the read log (who resolved which version,
    /// from which run and step); `--verify` checks both hash chains and fails when one is broken.
    Audit {
        /// Check both hash chains instead of listing; fails when a row was edited or removed.
        #[arg(long)]
        verify: bool,
        /// How many of the newest rows of each log to print (default 50).
        #[arg(long)]
        limit: Option<i64>,
        /// PostgreSQL or SQLite URL (defaults to `DATABASE_URL` env or `.blok/dev.sqlite`).
        #[arg(long)]
        db: Option<String>,
    },
}

/// `doctor`, or with `--reuse` or `--workflows` only that lint.
async fn dispatch_doctor(
    dir: &Path,
    command: &Command,
    probe: &dyn HostBinaryProbe,
) -> Result<String, BlokError> {
    let &Command::Doctor {
        reuse,
        min,
        workflows,
        json,
    } = command
    else {
        return Err(BlokError::unexpected("not a doctor command", "cli"));
    };
    if reuse {
        commands::reuse::cmd_doctor_reuse(dir, min, json)
    } else if workflows {
        commands::workflow_lint::cmd_doctor_workflows(dir, json)
    } else if json {
        Err(BlokError::invalid_input(
            "--json goes with --reuse or --workflows".to_owned(),
            "cli.doctor",
        ))
    } else {
        let found = diagnose(dir, probe).await;
        commands::security_fixes::add_to(found, &commands::security_fixes::pending(dir))
    }
}

/// The report of a plain `doctor`.
async fn diagnose(dir: &Path, probe: &dyn HostBinaryProbe) -> Result<String, BlokError> {
    let report = cmd_doctor(dir, probe)?;
    let sessions = commands::engine_loader::session_key_warning(dir).await?;
    Ok(format!("{report}{sessions}"))
}

#[cfg(unix)]
async fn dispatch_agent(action: blok_agent::cli::AgentAction) -> Result<String, BlokError> {
    blok_agent::cli::execute(action)
        .await
        .map_err(|e| BlokError::unexpected(e.to_string(), "blokctl agent"))
}

/// `build` and `deps`: the polyglot workers and their packages (ADR 0042).
async fn dispatch_build(dir: &Path, command: Command) -> Result<String, BlokError> {
    match command {
        Command::Build { langs, out } => cmd_build(dir, &langs, out.as_deref()).await,
        Command::Deps {
            action: DepsAction::Add { node, package },
        } => cmd_deps_add(dir, &node, &package).await,
        Command::Deps {
            action: DepsAction::Lock { langs },
        } => cmd_deps_lock(dir, &langs).await,
        Command::Deps {
            action: DepsAction::Ls,
        } => cmd_deps_ls(dir),
        _ => Err(BlokError::unexpected("not a build command", "cli")),
    }
}

/// Executes a parsed `Cli` command against `project_dir` and an injected `HostBinaryProbe`.
pub async fn execute_cli(
    cli: Cli,
    default_dir: &Path,
    probe: &dyn HostBinaryProbe,
) -> Result<String, BlokError> {
    let dir = cli.cwd.as_deref().unwrap_or(default_dir);
    match cli.command {
        Command::Init {
            name,
            runtimes,
            force,
        } => {
            let next = if name == "." {
                String::new()
            } else {
                format!("cd {name} && ")
            };
            cmd_init(dir, &name, &runtimes, force, probe)
                .map(|made| format!("{made}Next: {next}blokctl dev\n"))
        }
        Command::New { .. } | Command::Blueprints { .. } => scaffold(dir, cli.command, probe).await,
        Command::Runtime { action } => dispatch_runtime(dir, action, probe),
        Command::Doctor { .. } => dispatch_doctor(dir, &cli.command, probe).await,
        Command::Check { .. }
        | Command::Openapi { .. }
        | Command::Reference { .. }
        | Command::Mcp { .. }
        | Command::Edge { .. }
        | Command::Monitor { .. } => dispatch_tools(dir, cli.command).await,
        Command::Install { .. } | Command::Publish { .. } => {
            dispatch_registry(dir, cli.command).await
        }
        Command::Blocks { .. }
        | Command::Catalog { .. }
        | Command::Node { .. }
        | Command::Import { .. } => dispatch_catalog(dir, cli.command),
        Command::Add { .. } | Command::Upgrade { .. } | Command::Remove { .. } => {
            dispatch_ejectable(dir, cli.command).await
        }
        Command::Connection { action } => dispatch_connection(dir, action).await,
        Command::Test { .. }
        | Command::Run { .. }
        | Command::Rerun { .. }
        | Command::Eval { .. }
        | Command::Prove { .. } => Box::pin(dispatch_run(dir, cli.command, probe)).await,
        Command::Dev { .. } | Command::Serve { .. } | Command::Studio { .. } => {
            // Boxed: the largest future of all, which every other command would carry on its stack.
            Box::pin(dispatch_server(dir, cli.command, probe)).await
        }
        Command::Migrate { .. }
        | Command::Db { .. }
        | Command::Queue { .. }
        | Command::Cancel { .. }
        | Command::Stream { .. } => dispatch_migrate(dir, cli.command).await,
        Command::Build { .. } | Command::Deps { .. } => dispatch_build(dir, cli.command).await,
        Command::Deploy { action } => dispatch_deploy(dir, action),
        Command::Cloud { action } => dispatch_cloud(dir, action).await,
        #[cfg(unix)]
        Command::Agent { action } => dispatch_agent(action).await,
        #[cfg(unix)]
        Command::Objects { action } => commands::objects::cmd_objects(action).await,
        Command::Obs { action } => dispatch_obs(dir, action),
    }
}

fn dispatch_import(dir: &Path, source: &ImportSource) -> Result<String, BlokError> {
    let ImportSource::N8n {
        files,
        from,
        json,
        force,
    } = source;
    let ask = commands::import_n8n::ImportN8n {
        files,
        from: from.as_deref(),
        force: *force,
        json: *json,
    };
    commands::import_n8n::cmd_import_n8n(dir, &ask)
}

/// `blokctl mcp ...`: what a person does with the drafts an agent made.
#[derive(Debug, Subcommand)]
pub enum McpAction {
    /// List the drafts and which ones wait for you.
    Drafts,
    /// Show what a draft changes in the project.
    Diff { draft: String },
    /// Bring a proposed draft into the project, all of it or nothing, and delete the draft.
    Apply {
        draft: String,
        /// Also when the agent did not propose it, or changed it since: its checks may not pass.
        #[arg(long)]
        force: bool,
    },
    /// Open a pull request with a proposed draft, with its title, description and notes, and
    /// delete the draft. Your files and your branch stay as they are.
    ///
    /// It commits on top of the base branch as it is on `origin`, pushes a new branch, and opens
    /// the pull request with GitHub's `gh`; without `gh` it prints the link that opens it.
    Pr {
        draft: String,
        /// The branch it goes into: the main one of `origin` when unset.
        #[arg(long)]
        base: Option<String>,
        /// The new branch: `blok/<draft>` when unset.
        #[arg(long)]
        branch: Option<String>,
    },
    /// Delete a draft.
    Discard { draft: String },
    /// Answer one request, read from stdin, on a workflow of a draft (used by the server itself).
    #[command(hide = true)]
    Answer,
}

/// The commands that read the project (or a server) and write a report.
async fn dispatch_tools(dir: &Path, command: Command) -> Result<String, BlokError> {
    match command {
        Command::Openapi { out } => cmd_openapi(dir, out.as_deref()),
        Command::Reference { out, check } => {
            commands::reference::cmd_reference(out.as_deref().unwrap_or(dir), check)
        }
        Command::Monitor {
            host,
            token,
            interval,
            once,
        } => {
            cmd_monitor(&MonitorOptions {
                host,
                token,
                interval_secs: interval,
                once,
            })
            .await
        }
        Command::Check { db, json: true } => {
            commands::check::cmd_check_json(dir, db.as_deref()).await
        }
        Command::Check { db, .. } => commands::workflow::cmd_check_with(dir, db.as_deref()).await,
        Command::Edge { config, check } => {
            commands::edge::cmd_edge(&commands::edge::config_path(dir, &config), check).await
        }
        Command::Mcp {
            action,
            app,
            allow_code,
        } => Box::pin(mcp::execute(dir, action, &app, allow_code)).await,
        _ => cmd_check(dir).await,
    }
}

async fn dispatch_scale(args: &ScaleArgs) -> Result<String, BlokError> {
    let scale = crate::commands::cloud_hosts::Scale {
        min: args.min,
        max: args.max,
        target_inflight: args.target_inflight,
    };
    crate::commands::cloud_hosts::cmd_scale(&args.app, &scale, args.json).await
}

async fn dispatch_cloud(dir: &Path, action: CloudAction) -> Result<String, BlokError> {
    match action {
        CloudAction::Deploy {
            tier,
            region,
            team,
            name,
            base_image,
            local_docker,
            connections,
            env,
            database,
            database_account,
            direct,
        } => {
            let opts = CloudDeployOptions {
                tier,
                region,
                team,
                name,
                base_image,
                local_docker,
                connections,
                env,
                database,
                database_account,
                direct,
            };
            cmd_cloud_deploy(dir, &opts).await
        }
        CloudAction::Login { url, no_browser } => {
            crate::commands::cloud_api::cmd_cloud_login(url.as_deref(), no_browser).await
        }
        CloudAction::Logout => crate::commands::cloud_api::cmd_cloud_logout().await,
        CloudAction::Whoami => crate::commands::cloud_api::cmd_cloud_whoami().await,
        CloudAction::Logs {
            follow,
            name,
            direct,
        } => cmd_cloud_logs(dir, name.as_deref(), follow, direct).await,
        CloudAction::Verify { json } => {
            crate::commands::cloud_verify::cmd_cloud_verify(dir, json).await
        }
        CloudAction::Run { name, argv } => {
            let app = crate::commands::cloud::app_name(dir, name.as_deref())?;
            crate::commands::cloud_api::cmd_cloud_run(&app, &argv).await
        }
        CloudAction::Hosts { action } => dispatch_hosts(action).await,
        CloudAction::Scale(args) => dispatch_scale(&args).await,
        CloudAction::Bootstrap(args) => dispatch_bootstrap(args).await,
        CloudAction::Manage(action) => crate::commands::cloud_manage::dispatch(dir, action).await,
        CloudAction::Domains { action, name } => {
            use crate::commands::cloud_domains as domains;
            let app = crate::commands::cloud::app_name(dir, name.as_deref())?;
            match action.unwrap_or(DomainsAction::Ls) {
                DomainsAction::Ls => domains::cmd_domains_list(&app).await,
                DomainsAction::Add { host } => domains::cmd_domains_add(&app, &host).await,
                DomainsAction::Verify { host, wait } => {
                    domains::cmd_domains_verify(&app, &host, wait).await
                }
                DomainsAction::Rm { host } => domains::cmd_domains_remove(&app, &host).await,
            }
        }
    }
}

async fn dispatch_bootstrap(args: BootstrapArgs) -> Result<String, BlokError> {
    use crate::commands::cloud_bootstrap as boot;
    let opts = boot::Bootstrap {
        db: boot::database(args.db)?,
        host: args.host,
        ssh_port: args.ssh_port,
        ssh_key: args.ssh_key,
        control_plane: args.control_plane,
        image: args.image,
        operator: boot::operator(args.token, args.email)?,
        app: args.app,
    };
    boot::cmd_cloud_bootstrap(&opts).await
}

async fn dispatch_hosts(action: HostsAction) -> Result<String, BlokError> {
    use crate::commands::cloud_hosts as hosts;
    match action {
        HostsAction::Add {
            name,
            address,
            ssh_user,
            ssh_port,
            ssh_key,
            no_ssh,
            roles,
            team,
            json,
        } => {
            let opts = hosts::HostAdd {
                name,
                address,
                ssh_user,
                ssh_port,
                ssh_key,
                no_ssh,
                roles,
                team,
            };
            hosts::cmd_hosts_add(&opts, json).await
        }
        HostsAction::Ls { json } => hosts::cmd_hosts_list(json).await,
        HostsAction::Drain { id, json } => hosts::cmd_hosts_drain(&id, json).await,
        HostsAction::Reboot {
            id,
            allow_downtime,
            cancel,
            json,
            ..
        } => {
            let ask = if cancel {
                hosts::Reboot::Cancel
            } else {
                hosts::Reboot::Ask { allow_downtime }
            };
            hosts::cmd_hosts_reboot(id.as_deref(), ask, json).await
        }
        HostsAction::Rm { id, json } => hosts::cmd_hosts_remove(&id, json).await,
    }
}

async fn dispatch_migrate(dir: &Path, command: Command) -> Result<String, BlokError> {
    let action = match command {
        Command::Db { action } => {
            return match action {
                DbAction::Seed => commands::db::cmd_db_seed(dir).await,
                DbAction::Reset { no_seed } => commands::db::cmd_db_reset(dir, no_seed).await,
            };
        }
        Command::Queue { action } => return dispatch_queue(dir, action).await,
        Command::Cancel {
            run,
            key,
            reason,
            no_undo,
            db,
            json,
        } => {
            let ask = commands::cancel::Ask {
                run: run.as_deref(),
                key: key.as_deref(),
                reason: &reason,
                undo: !no_undo,
            };
            return commands::cancel::cmd_cancel(dir, ask, db.as_deref(), json).await;
        }
        Command::Stream { action } => return dispatch_stream(dir, action).await,
        Command::Migrate { action } => action,
        _ => return Err(BlokError::unexpected("not a database command", "cli")),
    };
    match action {
        MigrateAction::Status { db } => cmd_migrate_status(dir, db.as_deref()).await,
        MigrateAction::Up { db } => cmd_migrate_up(dir, db.as_deref()).await,
        MigrateAction::New { name } => cmd_migrate_new(dir, &name),
    }
}

async fn dispatch_queue(dir: &Path, action: QueueAction) -> Result<String, BlokError> {
    use commands::queue::{cmd_queue_dead, cmd_queue_ls, cmd_queue_retry};
    match action {
        QueueAction::Ls { db, json } => cmd_queue_ls(dir, db.as_deref(), json).await,
        QueueAction::Dead {
            queue,
            limit,
            db,
            json,
        } => cmd_queue_dead(dir, queue.as_deref(), (limit, db.as_deref(), json)).await,
        QueueAction::Retry { ids, all, db } => {
            cmd_queue_retry(dir, &ids, all.as_deref(), db.as_deref()).await
        }
    }
}

async fn dispatch_stream(dir: &Path, action: StreamAction) -> Result<String, BlokError> {
    use commands::stream::{ResetTarget, cmd_stream_ls, cmd_stream_reset, cmd_stream_tail};
    match action {
        StreamAction::Ls { db, json } => cmd_stream_ls(dir, db.as_deref(), json).await,
        StreamAction::Tail {
            stream,
            partition,
            limit,
            db,
            json,
        } => cmd_stream_tail(dir, &stream, (partition, limit), (db.as_deref(), json)).await,
        StreamAction::Reset {
            stream,
            group,
            earliest,
            latest,
            to_offset,
            to_time,
            partition,
            db,
        } => {
            let target = ResetTarget {
                earliest,
                latest,
                offset: to_offset,
                time: to_time,
            };
            cmd_stream_reset(dir, (&stream, &group), &target, (partition, db.as_deref())).await
        }
    }
}

fn dispatch_obs(dir: &Path, action: ObsAction) -> Result<String, BlokError> {
    match action {
        ObsAction::List => Ok(cmd_obs_list(dir)),
        ObsAction::Add {
            module,
            tier,
            otlp_endpoint,
            port,
            backend,
            notify,
        } if module == "alerting" => cmd_obs_add_with(
            dir,
            &module,
            &tier,
            otlp_endpoint.as_deref(),
            port,
            &AlertsOptions {
                backend: backend.as_deref().unwrap_or("prometheus"),
                notify: &notify,
            },
        ),
        ObsAction::Add {
            module,
            tier,
            otlp_endpoint,
            port,
            backend,
            notify,
        } if notify.is_empty() => cmd_obs_add_with_backend(
            dir,
            &module,
            &tier,
            otlp_endpoint.as_deref(),
            port,
            backend.as_deref(),
        ),
        ObsAction::Add { .. } => Err(BlokError::invalid_input(
            "--notify is for `blokctl obs add alerting --backend blok`",
            "cli.obs",
        )),
        ObsAction::ImportGrafana { file, out, force } => {
            cmd_obs_import_grafana(dir, &file, out.as_deref(), force)
        }
        ObsAction::Remove { module } => cmd_obs_remove(dir, &module),
        ObsAction::Status => cmd_obs_status(dir),
    }
}

/// `upgrade` alone is the whole project (async: it downloads); the rest is one block or connector.
async fn dispatch_ejectable(dir: &Path, command: Command) -> Result<String, BlokError> {
    match command {
        Command::Upgrade { target: None, args } => cmd_upgrade(dir, &args.into()).await,
        other => dispatch_block_cmd(dir, other),
    }
}

fn dispatch_catalog(dir: &Path, command: Command) -> Result<String, BlokError> {
    match command {
        Command::Catalog {
            action: CatalogAction::Search { words, from },
        } => cmd_catalog_search(&words, from.as_deref()),
        Command::Node { action } => dispatch_node(dir, action),
        Command::Blocks {
            action: BlocksAction::List,
        } => Ok(cmd_blocks_list()),
        Command::Import { source } => dispatch_import(dir, &source),
        _ => Err(BlokError::unexpected(
            "unexpected command in dispatch_catalog",
            "cli",
        )),
    }
}

fn dispatch_node(dir: &Path, action: NodeAction) -> Result<String, BlokError> {
    match action {
        NodeAction::Search { words, from, json } => cmd_node_search(&words, from.as_deref(), json),
        NodeAction::Add {
            id,
            version,
            from,
            force,
        } => cmd_node_add(dir, &id, version.as_deref(), from.as_deref(), force),
        NodeAction::Upgrade { id, version, from } => {
            cmd_node_upgrade(dir, &id, version.as_deref(), from.as_deref())
        }
        NodeAction::Remove { id, force } => cmd_node_remove(dir, &id, force),
        NodeAction::Publish {
            id,
            to,
            version,
            keywords,
            message,
        } => {
            let to = if to.is_absolute() { to } else { dir.join(to) };
            let options = PublishOptions {
                to,
                version,
                keywords,
                message,
            };
            cmd_node_publish(dir, &id, &options)
        }
    }
}

fn dispatch_block_cmd(dir: &Path, command: Command) -> Result<String, BlokError> {
    match command {
        Command::Add {
            target:
                BlockAddTarget::Block {
                    name,
                    adapter,
                    with,
                    access,
                    force,
                },
        } => cmd_add_block_with(dir, &name, &adapter, &with, access.as_deref(), force),
        Command::Add {
            target: BlockAddTarget::Connector { spec, from, force },
        } => cmd_add_connector(dir, &spec, from.as_deref(), force),
        Command::Add {
            target:
                BlockAddTarget::Recipe {
                    spec,
                    from,
                    access,
                    force,
                },
        } => cmd_add_recipe(dir, &spec, from.as_deref(), access.as_deref(), force),
        Command::Add {
            target: BlockAddTarget::Spa { force },
        } => cmd_add_spa(dir, force),
        Command::Upgrade {
            target: Some(BlockTarget::Block { name }),
            ..
        } => cmd_upgrade_block(dir, &name),
        Command::Upgrade {
            target: Some(BlockTarget::Connector { spec, from }),
            ..
        } => cmd_upgrade_connector(dir, &spec, from.as_deref()),
        Command::Remove {
            target: BlockRemoveTarget::Block { name, force },
        } => cmd_remove_block(dir, &name, force),
        Command::Remove {
            target: BlockRemoveTarget::Connector { name, force },
        } => cmd_remove_connector(dir, &name, force),
        _ => Err(BlokError::unexpected(
            "unexpected command in dispatch_block_cmd",
            "cli",
        )),
    }
}

fn dispatch_deploy(dir: &Path, action: DeployAction) -> Result<String, BlokError> {
    let DeployAction::Init {
        target,
        image,
        base_image,
        domain,
        studio,
    } = action;
    let (image, base_image) = (image.as_deref(), base_image.as_deref());
    cmd_deploy_init(dir, &target, image, base_image, domain.as_deref(), studio)
}

async fn dispatch_studio(dir: &Path, action: StudioAction) -> Result<String, BlokError> {
    match action {
        StudioAction::Keys { action } => commands::studio_keys::cmd_studio_keys(dir, action).await,
        StudioAction::Serve {
            host,
            port,
            db,
            app,
            tickets,
            studio_dir,
        } => {
            let opts = commands::studio_serve::StudioServe {
                host,
                port,
                db,
                app,
                tickets,
                studio_dir,
            };
            commands::studio_serve::cmd_studio_serve(dir, opts).await
        }
    }
}

async fn dispatch_server(
    dir: &Path,
    command: Command,
    probe: &dyn HostBinaryProbe,
) -> Result<String, BlokError> {
    match command {
        Command::Dev {
            host,
            port,
            db,
            memory,
            studio_dir,
            vm,
            workers,
            open,
        } => {
            let opts = DevOptions {
                host,
                port,
                db,
                memory,
                studio_dir,
                vm,
                workers,
                open,
            };
            crate::commands::services::dev_project(dir, &opts, probe).await
        }
        Command::Studio {
            action: Some(action),
            ..
        } => dispatch_studio(dir, action).await,
        Command::Studio { start, .. } => cmd_studio(dir, start, probe).await,
        Command::Serve {
            host,
            port,
            db,
            memory,
            jwt_secret,
            studio,
            studio_dir,
            workers,
            poll_ms,
            max_runs,
        } => {
            let resolved_port = port
                .or_else(|| std::env::var("PORT").ok().and_then(|v| v.parse().ok()))
                .unwrap_or(8080);
            let opts = ServeOptions {
                host,
                port: resolved_port,
                db,
                memory,
                jwt_secret,
                enable_studio: studio,
                studio_dir,
                enable_workers: workers,
                poll_ms,
                max_runs,
            };
            cmd_serve(dir, &opts, probe).await
        }
        _ => Err(BlokError::unexpected(
            "unexpected command in dispatch_server",
            "cli",
        )),
    }
}

async fn dispatch_registry(dir: &Path, command: Command) -> Result<String, BlokError> {
    match command {
        Command::Install {
            package,
            registry_dir,
            registry_url,
            token,
            require_provenance,
        } => {
            cmd_install(
                dir,
                &package,
                registry_dir.as_deref(),
                registry_url.as_deref(),
                token.as_deref(),
                require_provenance,
            )
            .await
        }
        Command::Publish {
            dir: artifact_dir,
            registry_url,
            token,
        } => cmd_publish(&artifact_dir, &registry_url, token.as_deref()).await,
        _ => Err(BlokError::unexpected(
            "unexpected command in dispatch_registry",
            "cli",
        )),
    }
}

/// `--db`, else `BLOK_TEST_DATABASE_URL`: the Postgres server test benches run on.
fn test_database(flag: Option<String>) -> Option<String> {
    flag.or_else(|| std::env::var("BLOK_TEST_DATABASE_URL").ok())
        .filter(|url| !url.trim().is_empty())
}

async fn dispatch_eval(dir: &Path, command: Command) -> Result<String, BlokError> {
    let Command::Eval {
        workflow,
        only,
        yes,
        max_cost,
        min,
        max_drop,
        against,
        no_save,
        parallel,
        json,
        db,
        add_run,
        app,
    } = command
    else {
        return Err(BlokError::unexpected("not eval", "cli"));
    };
    if let Some(run) = add_run {
        return eval::cmd_eval_add_run(dir, &workflow, &run, &app).await;
    }
    let database = test_database(db);
    let ask = eval::EvalAsk {
        workflow: &workflow,
        only,
        yes,
        max_cost,
        min,
        max_drop,
        against,
        no_save,
        parallel,
        json,
        database: database.as_deref(),
    };
    eval::cmd_eval(dir, &ask).await
}

fn share(text: &str) -> Result<f64, String> {
    let score: f64 = text.parse().map_err(|_| "is not a number".to_owned())?;
    let fits = (0.0..=1.0).contains(&score);
    fits.then_some(score)
        .ok_or_else(|| "goes from 0 to 1".to_owned())
}

fn positive(text: &str) -> Result<f64, String> {
    let money: f64 = text.parse().map_err(|_| "is not a number".to_owned())?;
    let fits = money.is_finite() && money > 0.0;
    fits.then_some(money)
        .ok_or_else(|| "must be more than 0".to_owned())
}

async fn dispatch_rerun(dir: &Path, command: Command) -> Result<String, BlokError> {
    let Command::Rerun {
        run,
        original,
        fill,
        key,
        dry_run,
        db,
        json,
    } = command
    else {
        return Err(BlokError::unexpected("not the rerun command", "cli"));
    };
    let again = commands::rerun::Again {
        run: &run,
        original,
        fill: &fill,
        key,
        dry_run,
    };
    commands::rerun::cmd_rerun(dir, again, db.as_deref(), json).await
}

/// `blokctl test` and `blokctl run`: call the project's nodes and workflows locally.
async fn dispatch_test(dir: &Path, command: Command) -> Result<String, BlokError> {
    match command {
        Command::Test {
            filters,
            json,
            builtin: true,
            ..
        } => cmd_test_builtin(&filters, json).await,
        Command::Test {
            json,
            faults: Some(workflow),
            input,
            auth,
            db,
            live,
            ..
        } => {
            let live = Live::new(live);
            let database = test_database(db);
            let run = commands::fault_test::FaultRun {
                workflow: &workflow,
                input: input.as_deref(),
                auth: auth.as_deref(),
                as_json: json || live.is_on(),
                database: database.as_deref(),
                live,
            };
            live.end(commands::fault_test::cmd_test_faults(dir, run).await)
        }
        Command::Test {
            filters,
            json,
            builtin: false,
            properties,
            seed,
            cases,
            db,
            junit,
            live,
            ..
        } => {
            let live = Live::new(live);
            let database = test_database(db);
            let extras = commands::node_test::TestExtras::workflows(junit).live(live);
            let report = commands::node_test::cmd_test_with(
                dir,
                &filters,
                json || live.is_on(),
                properties.then_some(PropertyRun { seed, cases }),
                database.as_deref(),
                &extras,
            );
            live.end(report.await)
        }
        _ => Err(BlokError::unexpected("not a test command", "cli")),
    }
}

async fn dispatch_run(
    dir: &Path,
    command: Command,
    probe: &dyn HostBinaryProbe,
) -> Result<String, BlokError> {
    match command {
        command @ Command::Rerun { .. } => dispatch_rerun(dir, command).await,
        command @ Command::Eval { .. } => dispatch_eval(dir, command).await,
        command @ Command::Test { .. } => dispatch_test(dir, command).await,
        Command::Run {
            id,
            input,
            run_id,
            db,
            connect,
        } => cmd_run(dir, &id, &input, run_id, db.as_deref(), &connect, probe).await,
        Command::Prove {
            filters,
            update,
            json,
            live,
            db,
        } => {
            let live = Live::new(live);
            let database = test_database(db);
            let how = commands::prove::ProveHow {
                update,
                as_json: json || live.is_on(),
                database: database.as_deref(),
                live,
            };
            live.end(commands::prove::cmd_prove(dir, &filters, how).await)
        }
        _ => Err(BlokError::unexpected("not a run command", "cli")),
    }
}

async fn scaffold(
    dir: &Path,
    command: Command,
    probe: &dyn HostBinaryProbe,
) -> Result<String, BlokError> {
    match command {
        Command::New {
            target: Some(target),
            ..
        } => dispatch_new(dir, target),
        Command::New {
            target: None,
            app,
            blueprint,
            from,
            force,
        } => dispatch_new_app(dir, app, blueprint, from, force, probe).await,
        Command::Blueprints {
            action: BlueprintsAction::List { from },
        } => cmd_blueprints_list(from.as_deref()),
        Command::Blueprints {
            action: BlueprintsAction::Show { name, from },
        } => cmd_blueprints_show(&name, from.as_deref()),
        _ => Err(BlokError::unexpected("not a scaffold command", "cli")),
    }
}

async fn dispatch_new_app(
    dir: &Path,
    app: Option<String>,
    blueprint: Option<String>,
    from: Option<String>,
    force: bool,
    probe: &dyn HostBinaryProbe,
) -> Result<String, BlokError> {
    let Some(blueprint) = blueprint else {
        return Err(BlokError::invalid_input(
            "`blokctl new` makes a node, a workflow, or an app from a blueprint.",
            "cli.new",
        )
        .with_remediation(
            "`blokctl new node <id>`, `blokctl new workflow <name>`, or `blokctl new <app> --blueprint <name>` (`blokctl blueprints list`).",
        ));
    };
    let name = app.unwrap_or_else(|| ".".to_owned());
    let app = NewApp {
        name: &name,
        blueprint: &blueprint,
        from: from.as_deref(),
        force,
    };
    cmd_new_app(dir, &app, probe).await
}

fn dispatch_new(dir: &Path, target: NewTarget) -> Result<String, BlokError> {
    match target {
        NewTarget::Node { id, runtime } => cmd_new_node(dir, &id, &runtime),
        NewTarget::Workflow {
            name,
            method,
            path,
            node,
        } => cmd_new_workflow(dir, &name, &method, path.as_deref(), &node),
    }
}

fn dispatch_runtime(
    dir: &Path,
    action: RuntimeAction,
    probe: &dyn HostBinaryProbe,
) -> Result<String, BlokError> {
    match action {
        RuntimeAction::List => Ok(cmd_runtime_list(probe)),
        RuntimeAction::Add {
            runtime,
            allow_missing,
            endpoint,
            port,
        } => cmd_runtime_add(
            dir,
            &runtime,
            allow_missing,
            endpoint.as_deref(),
            port,
            probe,
        ),
        RuntimeAction::Remove { runtime } => cmd_runtime_remove(dir, &runtime),
    }
}

async fn dispatch_connection(dir: &Path, action: ConnectionAction) -> Result<String, BlokError> {
    use crate::connection_store::cmd;
    match action {
        ConnectionAction::Add {
            provider,
            name,
            fields,
        } => cmd_connection_add(dir, &provider, &name, &fields),
        ConnectionAction::List => cmd_connection_list(dir),
        ConnectionAction::Remove { name } => cmd_connection_remove(dir, &name),
        ConnectionAction::Seal => commands::workflow::cmd_connection_seal(dir),
        ConnectionAction::Unseal => commands::workflow::cmd_connection_unseal(dir),
        ConnectionAction::Rotate {
            name,
            from,
            grace,
            db,
            by,
        } => {
            cmd::cmd_rotate(
                dir,
                &name,
                &from,
                grace.as_deref(),
                db.as_deref(),
                by.as_deref(),
            )
            .await
        }
        ConnectionAction::Versions { name, db } => {
            cmd::cmd_versions(dir, &name, db.as_deref()).await
        }
        ConnectionAction::Destroy {
            name,
            version,
            db,
            by,
        } => cmd::cmd_destroy(dir, &name, version, db.as_deref(), by.as_deref()).await,
        ConnectionAction::Audit { verify, limit, db } => {
            cmd::cmd_audit(dir, verify, limit, db.as_deref()).await
        }
        account => dispatch_account(dir, account).await,
    }
}

async fn dispatch_account(dir: &Path, action: ConnectionAction) -> Result<String, BlokError> {
    use crate::connection_store::cmd_accounts as cmd;
    match action {
        ConnectionAction::Connect {
            name,
            connectors,
            client,
            grant,
            url,
            port,
            from,
            db,
            by,
            no_open,
            no_sign_in,
        } => {
            let options = cmd::ConnectOptions {
                connectors,
                client,
                grant,
                url,
                port,
                catalog: from,
                db,
                by,
                no_open,
                no_sign_in,
            };
            cmd::cmd_connect(dir, &name, &options).await
        }
        ConnectionAction::Disconnect { name, db, by } => {
            cmd::cmd_disconnect(dir, &name, db.as_deref(), by.as_deref()).await
        }
        ConnectionAction::Status { json, db } => cmd::cmd_status(dir, json, db.as_deref()).await,
        ConnectionAction::Rekey { db, by } => {
            cmd::cmd_rekey(dir, db.as_deref(), by.as_deref()).await
        }
        _ => Err(BlokError::unexpected("not an account command", "cli")),
    }
}
