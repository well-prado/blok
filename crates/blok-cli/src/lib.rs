//! Native Rust `blokctl` CLI library (Ring 4).
//!
//! Zero `process::exit()` inside commands: every handler returns `Result<String, BlokError>` and
//! accepts `HostBinaryProbe` via DIP for deterministic testing across simulated host OSes.
#![forbid(unsafe_code)]

pub mod agent_docs;
pub mod commands;
pub mod migrate_v2;
pub mod project;

use std::path::{Path, PathBuf};

use blok_domain::BlokError;
use blok_engine::HostBinaryProbe;
use clap::{Parser, Subcommand};

use crate::commands::dev::cmd_dev;
use crate::commands::runtime::{
    cmd_doctor, cmd_init, cmd_runtime_add, cmd_runtime_list, cmd_runtime_remove,
};
use crate::commands::scaffold::{cmd_new_node, cmd_new_workflow};
use crate::commands::workflow::{
    cmd_add_block, cmd_blocks_list, cmd_check, cmd_connection_add, cmd_connection_list,
    cmd_connection_remove, cmd_install, cmd_migrate_v2, cmd_openapi, cmd_publish, cmd_remove_block,
    cmd_run, cmd_upgrade_block,
};

#[derive(Debug, Parser)]
#[command(
    name = "blokctl",
    version,
    about = "Blok 3 native CLI — modular runtimes, two-layer Marketplace, zero-Java checker"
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
    /// Initialize a new Blok project and check selected runtimes on this machine.
    Init {
        #[arg(default_value = "my-blok-app")]
        name: String,
        /// Comma-separated runtime ids (e.g. `runtime.wasi,runtime.nodejs,runtime.python3`).
        #[arg(long, value_delimiter = ',')]
        runtimes: Vec<String>,
    },
    /// Manage modular pluggable runtimes for this project.
    Runtime {
        #[command(subcommand)]
        action: RuntimeAction,
    },
    /// Scaffold a new custom node (`domain/name@1`) or HTTP workflow.
    New {
        #[command(subcommand)]
        target: NewTarget,
    },
    /// Check host runtimes, blok.lock SRI integrity, and static workflow contracts.
    Doctor,
    /// Statically check all workflows and emit `.blok/project-workflow.schema.json`.
    Check,
    /// Generate `OpenAPI` 3.1 JSON for all HTTP workflows.
    Openapi {
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Install a Layer 1 SRI-verified WASI/node package into `blok.lock`.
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
    /// Publish an SRI-hashed Layer 1 package directory to a remote HTTP/HTTPS registry.
    Publish {
        /// Directory containing `package.json`, `contract.json`, and the artifact binary.
        dir: PathBuf,
        #[arg(long)]
        registry_url: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Browse the official Layer 2 modular block catalog.
    Blocks {
        #[command(subcommand)]
        action: BlocksAction,
    },
    /// Eject a Layer 2 modular block (`@blok/auth`, `@blok/billing`, `@blok/storage`, `@blok/teams`, ...).
    Add {
        #[command(subcommand)]
        target: BlockAddTarget,
    },
    /// Upgrade an ejected Layer 2 modular block via lossless 3-way merge.
    Upgrade {
        #[command(subcommand)]
        target: BlockTarget,
    },
    /// Safely remove an ejected Layer 2 modular block (protects user-modified files).
    Remove {
        #[command(subcommand)]
        target: BlockRemoveTarget,
    },
    /// Manage isolated `S10` external service connections (`.blok/connections.secret.json`).
    Connection {
        #[command(subcommand)]
        action: ConnectionAction,
    },
    /// Migrate legacy Blok 2.x JSON workflows to canonical Blok 3 IR.
    Migrate {
        #[command(subcommand)]
        target: MigrateTarget,
    },
    /// Execute a node or workflow locally after verifying host runtime readiness.
    Run {
        id: String,
        #[arg(long, default_value = "{}")]
        input: String,
        #[arg(long)]
        run_id: Option<String>,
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
    },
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
pub enum BlocksAction {
    List,
}

#[derive(Debug, Subcommand)]
pub enum RuntimeAction {
    List,
    Add {
        runtime: String,
        #[arg(long)]
        allow_missing: bool,
    },
    Remove {
        runtime: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum BlockAddTarget {
    Block {
        name: String,
        #[arg(long = "db", default_value = "memory")]
        adapter: String,
        #[arg(long)]
        force: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum BlockTarget {
    Block { name: String },
}

#[derive(Debug, Subcommand)]
pub enum BlockRemoveTarget {
    Block {
        name: String,
        #[arg(long)]
        force: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum ConnectionAction {
    Add {
        provider: String,
        #[arg(long)]
        name: String,
        #[arg(long = "field")]
        fields: Vec<String>,
    },
    List,
    Remove {
        name: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum MigrateTarget {
    V2 {
        input: PathBuf,
        #[arg(long)]
        out: Option<PathBuf>,
    },
}

/// Executes a parsed `Cli` command against `project_dir` and an injected `HostBinaryProbe`.
pub async fn execute_cli(
    cli: Cli,
    default_dir: &Path,
    probe: &dyn HostBinaryProbe,
) -> Result<String, BlokError> {
    let dir = cli.cwd.as_deref().unwrap_or(default_dir);
    match cli.command {
        Command::Init { name, runtimes } => cmd_init(dir, &name, &runtimes, probe),
        Command::New { target } => dispatch_new(dir, target),
        Command::Runtime { action } => dispatch_runtime(dir, action, probe),
        Command::Doctor => cmd_doctor(dir, probe),
        Command::Check => cmd_check(dir),
        Command::Openapi { out } => cmd_openapi(dir, out.as_deref()),
        Command::Install { .. } | Command::Publish { .. } => {
            dispatch_registry(dir, cli.command).await
        }
        Command::Blocks {
            action: BlocksAction::List,
        } => Ok(cmd_blocks_list()),
        Command::Add {
            target:
                BlockAddTarget::Block {
                    name,
                    adapter,
                    force,
                },
        } => cmd_add_block(dir, &name, &adapter, force),
        Command::Upgrade {
            target: BlockTarget::Block { name },
        } => cmd_upgrade_block(dir, &name),
        Command::Remove {
            target: BlockRemoveTarget::Block { name, force },
        } => cmd_remove_block(dir, &name, force),
        Command::Connection { action } => dispatch_connection(dir, action),
        Command::Migrate {
            target: MigrateTarget::V2 { input, out },
        } => cmd_migrate_v2(&input, out.as_deref()),
        Command::Run { id, input, run_id } => cmd_run(dir, &id, &input, run_id, probe).await,
        Command::Dev {
            host,
            port,
            db,
            memory,
            studio_dir,
        } => {
            cmd_dev(
                dir,
                &host,
                port,
                db.as_deref(),
                memory,
                studio_dir.as_deref(),
                probe,
            )
            .await
        }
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
        } => cmd_runtime_add(dir, &runtime, allow_missing, probe),
        RuntimeAction::Remove { runtime } => cmd_runtime_remove(dir, &runtime),
    }
}

fn dispatch_connection(dir: &Path, action: ConnectionAction) -> Result<String, BlokError> {
    match action {
        ConnectionAction::Add {
            provider,
            name,
            fields,
        } => cmd_connection_add(dir, &provider, &name, &fields),
        ConnectionAction::List => cmd_connection_list(dir),
        ConnectionAction::Remove { name } => cmd_connection_remove(dir, &name),
    }
}
