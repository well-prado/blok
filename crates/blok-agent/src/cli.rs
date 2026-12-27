//! `blokctl agent enroll|run`.

use std::io::BufRead as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use clap::{Subcommand, ValueEnum};

use crate::agent::Agent;
use crate::builds::Builder;
use crate::control::{HttpControl, default_client};
use crate::edge::{CaddyEdge, Edge, FileEdge, NoEdge};
use crate::fsutil::Owner;
use crate::history::{History, live_dir};
use crate::identity::DataDir;
use crate::jobs::Jobs;
use crate::ledger::Ledger;
use crate::mesh::{Mesh, NoopMesh, WgMesh};
use crate::peer::{PEER_PORT, PeerImages, PeerState, server_config};
use crate::reboot::Machine;
use crate::reconcile::{Reconciler, ReconcilerOptions};
use crate::runtime::{PodmanRuntime, ProcessRuntime, Runtime};
use crate::sandbox::{
    Metadata, PodmanSandboxes, Sandboxes, Store, load_firewall, write_back_early,
};
use crate::saved::{Saved, SystemdCreds};
use crate::{Result, note};

const DEFAULT_DATA: &str = "/var/lib/blok-agent";

/// Where instances run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum RuntimeKind {
    Podman,
    Process,
}

/// Which edge the agent drives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum EdgeKind {
    /// Caddy; it does not count requests per second.
    Caddy,
    /// `blokctl edge`, through the file it watches.
    File,
}

/// `blokctl agent …`
#[derive(Debug, Subcommand)]
pub enum AgentAction {
    /// Enroll this host with the control plane. Reads the one-time enrollment token (`bke_…`) from stdin.
    Enroll {
        /// The control plane's URL (`https://cloud.example.com`).
        #[arg(long)]
        control: String,
        /// The agent's data folder (identity, token, keys, ledger).
        #[arg(long, default_value = DEFAULT_DATA)]
        data: PathBuf,
    },
    /// Run the agent: heartbeat, ledger, reconciler, edge, mesh and the mTLS peer API.
    Run(Box<RunArgs>),
}

/// `blokctl agent run` flags.
#[derive(Debug, clap::Args)]
pub struct RunArgs {
    /// The control plane's URL (default: the one enrollment stored).
    #[arg(long)]
    pub control: Option<String>,
    /// The agent's data folder.
    #[arg(long, default_value = DEFAULT_DATA)]
    pub data: PathBuf,
    /// Where env files and certificates go (tmpfs).
    #[arg(long, default_value = "/run/blok-agent")]
    pub run_dir: PathBuf,
    /// Where instances run.
    #[arg(long, value_enum, default_value = "podman")]
    pub runtime: RuntimeKind,
    /// The command of `--runtime process`, split on spaces; `{port}`, `{id}`, `{app}`, `{release}`, `{image}`, `{bind}` are replaced.
    #[arg(long, default_value = "blokctl serve --port {port}")]
    pub exec: String,
    /// The edge to drive.
    #[arg(long, value_enum, default_value = "caddy")]
    pub edge: EdgeKind,
    /// Caddy's admin API: a Unix socket (`unix//path`) or a URL.
    #[arg(long, default_value = blok_cloud_core::render::CADDY_ADMIN)]
    pub caddy_admin: String,
    /// The file `--edge file` writes for `blokctl edge --config` (default `<run-dir>/edge.json`).
    #[arg(long)]
    pub edge_file: Option<PathBuf>,
    /// That edge's admin socket (default: beside the file, `edge.sock`).
    #[arg(long)]
    pub edge_socket: Option<PathBuf>,
    /// The user that edge runs as, given the file and the certificates (default: the agent's own).
    #[arg(long)]
    pub edge_user: Option<String>,
    /// Leave `WireGuard` and `nftables` alone (a single host, or tests).
    #[arg(long)]
    pub no_mesh: bool,
    /// Seconds a draining instance keeps running before SIGTERM.
    #[arg(long, default_value_t = 30)]
    pub drain_seconds: u64,
    /// Seconds between reconciler passes.
    #[arg(long, default_value_t = 5)]
    pub reconcile_seconds: u64,
    /// The address instances listen on (default: the mesh address).
    #[arg(long)]
    pub bind: Option<String>,
    /// Do not serve the mTLS peer API.
    #[arg(long)]
    pub no_peer: bool,
    /// Run sandboxes: containers of anyone's image under gVisor. For a host that runs nothing else.
    #[arg(long)]
    pub sandboxes: bool,
    /// A private address every sandbox may reach, `<address>[/<prefix>]:<port>`: for tests, never where
    /// people who do not trust each other run code.
    #[arg(long, requires = "sandboxes")]
    pub sandbox_allow: Vec<String>,
}

/// Runs one `blokctl agent` action; answers what to print.
pub async fn execute(action: AgentAction) -> Result<String> {
    match action {
        AgentAction::Enroll { control, data } => enroll(&control, data).await,
        AgentAction::Run(args) => run(*args).await,
    }
}

async fn enroll(control: &str, data: PathBuf) -> Result<String> {
    let mut token = String::new();
    std::io::stdin().lock().read_line(&mut token)?;
    let dir = DataDir::new(data);
    let facts = crate::sysinfo::host_facts(dir.root().parent().unwrap_or(dir.root()));
    let identity =
        crate::identity::enroll(&dir, &default_client()?, control, token.trim(), facts).await?;
    Ok(format!(
        "enrolled as {} (mesh {}); start it with `blokctl agent run --data {}`\n",
        identity.host_id,
        identity.mesh_address,
        dir.root().display()
    ))
}

/// The mesh address without its prefix length (`10.90.0.1/32` → `10.90.0.1`).
fn bare_address(addr: &str) -> String {
    addr.split('/').next().unwrap_or(addr).to_owned()
}

fn build_runtime(args: &RunArgs, dir: &DataDir, ledger: &Arc<Ledger>) -> Result<Arc<dyn Runtime>> {
    Ok(match args.runtime {
        RuntimeKind::Podman => {
            let peers = PeerImages::new(dir, Arc::clone(ledger), PEER_PORT)?;
            let frozen = dir.root().join("frozen");
            Arc::new(
                PodmanRuntime::default()
                    .with_peers(peers)
                    .with_frozen(frozen)
                    .with_live(live_dir(&dir.logs())),
            )
        }
        RuntimeKind::Process => {
            let command = args.exec.split_whitespace().map(str::to_owned).collect();
            let live = live_dir(&dir.logs());
            Arc::new(ProcessRuntime::new(command, &args.run_dir)?.with_live(live))
        }
    })
}

fn build_edge(args: &RunArgs) -> Result<Arc<dyn Edge>> {
    if args.sandboxes {
        return Ok(Arc::new(NoEdge));
    }
    Ok(match args.edge {
        EdgeKind::Caddy => Arc::new(CaddyEdge::new(&args.caddy_admin)?),
        EdgeKind::File => {
            let path = args
                .edge_file
                .clone()
                .unwrap_or_else(|| args.run_dir.join("edge.json"));
            let socket = args
                .edge_socket
                .clone()
                .unwrap_or_else(|| path.with_extension("sock"));
            let owner = args.edge_user.as_deref().map(Owner::named).transpose()?;
            Arc::new(FileEdge::with(path, socket, owner)?)
        }
    })
}

fn build_mesh(args: &RunArgs, dir: &DataDir) -> Arc<dyn Mesh> {
    if args.no_mesh {
        return Arc::new(NoopMesh);
    }
    Arc::new(WgMesh {
        iface: blok_cloud_core::render::WG_INTERFACE.into(),
        wg_dir: PathBuf::from("/etc/wireguard"),
        private_key: dir.wg_private(),
        nft_file: dir.root().join("blok.nft"),
    })
}

async fn run(args: RunArgs) -> Result<String> {
    let dir = DataDir::new(&args.data);
    let identity = dir.load_identity()?;
    let control_url = args
        .control
        .clone()
        .unwrap_or_else(|| identity.control_url.clone());
    let control = Arc::new(HttpControl::new(&control_url, &dir.load_token()?)?);
    let sandbox_control = control.clone();
    let ledger = Arc::new(Ledger::open(&dir.ledger())?);
    let runtime = build_runtime(&args, &dir, &ledger)?;
    let bind = args
        .bind
        .clone()
        .unwrap_or_else(|| bare_address(&identity.mesh_address));
    let mut opts = ReconcilerOptions::new(&bind, &args.run_dir);
    opts.drain = Duration::from_secs(args.drain_seconds);
    let reconciler = Reconciler::new(
        Arc::clone(&runtime),
        build_edge(&args)?,
        build_mesh(&args, &dir),
        control.clone(),
        opts,
    )?;
    let saved = Saved::new(dir.saved(), Arc::new(SystemdCreds));
    let reconciler = Arc::new(reconciler.with_saved(saved));
    let blokctl = std::env::current_exe()?;
    let builder = Arc::new(Builder::new(
        Arc::clone(&runtime),
        control.clone(),
        dir.root().join("builds"),
        blokctl,
    ));
    let jobs = Arc::new(Jobs::new(
        Arc::clone(&runtime),
        control.clone(),
        args.run_dir.join("jobs"),
    ));
    let agent = Agent::new(
        &identity.host_id,
        dir.root().to_path_buf(),
        ledger,
        Arc::clone(&reconciler),
        Some(builder),
        control,
    );
    let agent = with_reboots(agent.with_jobs(jobs), args.runtime);
    let agent = Arc::new(if args.sandboxes {
        agent.with_sandboxes(start_sandboxes(&args, &dir, sandbox_control).await?)
    } else {
        start_history(agent, &dir)
    });
    let every = Duration::from_secs(args.reconcile_seconds.max(1));
    tokio::spawn(Arc::clone(&reconciler).run(agent.subscribe(), every));
    if !args.no_peer {
        spawn_peer(&dir, &identity.host_id, &bind, &agent, runtime)?;
    }
    tokio::spawn(Arc::clone(&agent).heartbeat_loop());
    note(&format!(
        "running as {} against {control_url}",
        identity.host_id
    ));
    wait_for_shutdown().await;
    Ok("agent stopped\n".to_owned())
}

/// Only for a host of its own: with `process` the agent runs on somebody's machine.
fn with_reboots(agent: Agent, runtime: RuntimeKind) -> Agent {
    match runtime {
        RuntimeKind::Podman => agent.with_machine(Machine::default()),
        RuntimeKind::Process => agent,
    }
}

/// Keeps the apps' log lines. A store that does not open costs the history, never the apps.
fn start_history(agent: Agent, dir: &DataDir) -> Agent {
    match History::open(&dir.logs()) {
        Ok(history) => {
            let history = Arc::new(history);
            tokio::spawn(Arc::clone(&history).run(agent.subscribe()));
            agent.with_history(history)
        }
        Err(e) => {
            note(&format!("log history: {e}"));
            agent
        }
    }
}

/// The firewall and the metadata are there before the first sandbox is.
async fn start_sandboxes(
    args: &RunArgs,
    dir: &DataDir,
    control: Arc<HttpControl>,
) -> Result<Arc<Sandboxes>> {
    let store = Store::new(dir.root().join("sandboxes"))?;
    load_firewall(&store, &args.sandbox_allow).await?;
    write_back_early();
    let host = PodmanSandboxes::new(store.clone(), args.run_dir.join("sandboxes")).await?;
    let metadata = Metadata::default();
    metadata.clone().serve().await?;
    let sandboxes = Sandboxes::new(Arc::new(host), store, control, metadata);
    sandboxes.resume()?;
    tokio::spawn(Arc::clone(&sandboxes).run());
    Ok(sandboxes)
}

/// Serves the peer API once `bind` exists: on a host's first start the mesh interface comes up only
/// after the first config, so the address is waited for and the agent goes on meanwhile.
fn spawn_peer(
    dir: &DataDir,
    host_id: &str,
    bind: &str,
    agent: &Arc<Agent>,
    runtime: Arc<dyn Runtime>,
) -> Result<()> {
    let tls = server_config(
        &std::fs::read_to_string(dir.tls_cert())?,
        &std::fs::read_to_string(dir.tls_key())?,
        &std::fs::read_to_string(dir.ca())?,
    )?;
    let ledger = Arc::clone(agent.ledger());
    let state = PeerState {
        host_id: host_id.to_owned(),
        runtime,
        generation: Arc::new(move || ledger.generation()),
    };
    let bind = bind.to_owned();
    tokio::spawn(async move {
        let listener = bind_when_up(&bind, PEER_PORT).await;
        crate::peer::serve(listener, tls, state).await;
    });
    Ok(())
}

/// Binds `address:port`, trying again every 2 s until it works; the first failure is noted.
async fn bind_when_up(address: &str, port: u16) -> tokio::net::TcpListener {
    let mut noted = false;
    loop {
        match tokio::net::TcpListener::bind((address, port)).await {
            Ok(listener) => return listener,
            Err(e) if !noted => {
                note(&format!("peer api waits for {address}:{port}: {e}"));
                noted = true;
            }
            Err(_) => {}
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

async fn wait_for_shutdown() {
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    tokio::select! {
        () = term => {}
        _ = tokio::signal::ctrl_c() => {}
    }
}
