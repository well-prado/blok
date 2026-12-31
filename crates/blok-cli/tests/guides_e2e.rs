//! Every guide in `docs/guides/` runs: its marked code blocks are its test.
//!
//! A fenced block whose info string holds `guide-test` is a shell step; a block with
//! `file=<path>` writes that file (relative to the shell's current directory at that point).
//! The steps of one guide run in order in one `bash -euo pipefail` script, in a fresh temporary
//! directory, with the freshly built `blokctl` first on `PATH`; a step that exits non-zero fails
//! the guide. `127.0.0.1:3000`, `localhost:3000` and `--port 3000` become a free port, so guides
//! run side by side. A block marked `guide-server` is one command that keeps running: the test puts it
//! in the background on the guide's port and waits for its `/health`. A block with `requires=<tool>` (a language toolchain) runs only when that
//! tool is on `PATH`, and is skipped in the main CI job (`CI` set without `BLOK_POLYGLOT_E2E=1`);
//! the polyglot job sets `BLOK_POLYGLOT_REQUIRE=all`, which turns a missing tool into a failure.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fmt::Write as _;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_blokctl");
const GUIDE_TIMEOUT: Duration = Duration::from_mins(6);

/// Every guide, by file stem. `guides_are_all_tested` fails when a guide is missing here.
const GUIDES: &[&str] = &[
    "workflows",
    "catalog",
    "testing",
    "auth",
    "auth-tenants",
    "database",
    "queues",
    "mail",
    "storage",
    "webhooks",
    "teams",
    "billing",
    "blok-cloud",
    "pipelines",
    "deploy",
    "observability",
    "own-observability",
    "languages",
    "streaming",
    "two-way-requests",
    "connections",
    "customer-connections",
    "connected-accounts",
    "live-routes",
    "streamed-answers",
    "studio",
    "studio-workflows",
    "studio-api",
    "channel-triggers",
    "failed-runs",
    "releases",
    "request-limits",
    "mcp",
    "building-with-agents",
    "forms",
    "modular-projects",
    "edge",
    "objects",
    "oidc-provider",
    "social-sign-in",
    "outside-services",
    "query-builders",
    "realtime",
    "socketio",
    "stopping-runs",
    "pausing",
    "storing-nothing",
    "finding-runs",
    "time-limits",
    "running-again",
    "ai-costs",
    "evaluating-ai",
    "approvals",
    "agents",
    "import-n8n",
    "studio-dashboards",
];

/// Guides that set up a machine (packages, users, `systemd` services), so they run only where that
/// machine is thrown away: `.github/workflows/vps.yml`, with `--ignored`.
const HOST_GUIDES: &[&str] = &["vps"];

fn guides_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/guides")
}

#[derive(Debug)]
struct Block {
    line: usize,
    info: String,
    body: String,
}

/// The fenced code blocks of a markdown file, with the line each one opens on.
fn fenced_blocks(markdown: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut open: Option<(String, Block)> = None;
    for (index, line) in markdown.lines().enumerate() {
        let trimmed = line.trim_start();
        match open.take() {
            None => {
                let ticks = trimmed.chars().take_while(|c| *c == '`').count();
                if ticks >= 3 {
                    let fence = "`".repeat(ticks);
                    let info = trimmed[ticks..].trim().to_string();
                    let block = Block {
                        line: index + 1,
                        info,
                        body: String::new(),
                    };
                    open = Some((fence, block));
                }
            }
            Some((fence, mut block)) => {
                if trimmed.starts_with(&fence) && trimmed.trim_end() == fence {
                    blocks.push(block);
                } else {
                    block.body.push_str(line);
                    block.body.push('\n');
                    open = Some((fence, block));
                }
            }
        }
    }
    blocks
}

fn attr<'a>(info: &'a str, key: &str) -> Option<&'a str> {
    info.split_whitespace()
        .find_map(|word| word.strip_prefix(key)?.strip_prefix('='))
}

fn on_path(tool: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(tool).is_file()))
}

/// Why a block that needs `tool` is skipped here (`None`: it runs); `Err` when it must run and
/// cannot.
fn tool_skip(tool: &str) -> Result<Option<String>, String> {
    let required = std::env::var("BLOK_POLYGLOT_REQUIRE").unwrap_or_default();
    let must = required == "all" || required.split(',').any(|t| t.trim() == tool);
    let polyglot = std::env::var("BLOK_POLYGLOT_E2E").is_ok_and(|v| v == "1");
    if !on_path(tool) {
        return if must {
            Err(format!(
                "`{tool}` is not on PATH and BLOK_POLYGLOT_REQUIRE={required}"
            ))
        } else {
            Ok(Some(format!("`{tool}` is not on PATH")))
        };
    }
    if std::env::var_os("CI").is_some() && !polyglot && !must {
        return Ok(Some(
            "CI runs language steps in the polyglot job (BLOK_POLYGLOT_E2E=1)".to_string(),
        ));
    }
    Ok(None)
}

/// A port no other guide of this run gets, below the range the system hands out (32768 and up on
/// Linux): one it picked and released could go to another guide's server before this one's binds
/// it, and the guide then talked to the wrong app (BLOK-240).
fn free_port() -> u16 {
    static NEXT: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(21_000);
    loop {
        let port = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        assert!(port < 32_000, "no free port for a guide");
        if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
}

/// The guide as one bash script: shell steps as they are, files as quoted heredocs.
fn guide_script(name: &str, markdown: &str, port: u16) -> Result<(String, usize), String> {
    let mut script = String::from(
        "set -euo pipefail\n\
         cleanup() { for pid in $(jobs -p); do kill \"$pid\" 2>/dev/null || true; done; wait 2>/dev/null || true; }\n\
         trap cleanup EXIT\n",
    );
    let mut steps = 0;
    for block in fenced_blocks(markdown) {
        let file = attr(&block.info, "file");
        let says = |mark: &str| block.info.split_whitespace().any(|w| w == mark);
        let server = says("guide-server");
        if file.is_none() && !server && !says("guide-test") {
            continue;
        }
        steps += 1;
        let at = format!("{name}.md:{}", block.line);
        if let Some(tool) = attr(&block.info, "requires")
            && let Some(why) = tool_skip(tool)?
        {
            writeln!(script, "echo '--- {at}: skipped: {why}'").unwrap();
            continue;
        }
        writeln!(script, "echo '--- {at}'").unwrap();
        let body = block
            .body
            .replace("127.0.0.1:3000", &format!("127.0.0.1:{port}"))
            .replace("localhost:3000", &format!("localhost:{port}"))
            .replace("--port 3000", &format!("--port {port}"));
        match file {
            Some(path) => {
                let marker = "BLOK_GUIDE_FILE_END";
                assert!(!body.contains(marker), "{at}: the file holds {marker}");
                writeln!(
                    script,
                    "mkdir -p \"$(dirname '{path}')\"\ncat > '{path}' <<'{marker}'\n{body}{marker}"
                )
                .unwrap();
            }
            None if server => writeln!(
                script,
                "{} --port {port} > .guide-server.log 2>&1 &\n\
                 curl -s -o /dev/null --retry 30 --retry-connrefused --retry-delay 1 http://127.0.0.1:{port}/health",
                body.trim()
            )
            .unwrap(),
            None => script.push_str(&body),
        }
    }
    Ok((script, steps))
}

fn run_guide(name: &str) {
    let markdown = std::fs::read_to_string(guides_dir().join(format!("{name}.md"))).unwrap();
    let port = free_port();
    let (script, steps) = guide_script(name, &markdown, port).unwrap_or_else(|e| panic!("{e}"));
    assert!(steps > 0, "{name}.md has no `guide-test` or `file=` block");

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let stem = name.trim_start_matches("../");
    let dir = std::env::temp_dir().join(format!("blok-guide-{stem}-{nanos}"));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(".guide.sh"), &script).unwrap();
    let log_path = dir.join(".guide.log");
    let log = std::fs::File::create(&log_path).unwrap();
    let bin_dir = Path::new(BIN).parent().unwrap();
    let path_var = std::env::var_os("PATH").unwrap_or_default();
    let mut paths = vec![bin_dir.to_path_buf()];
    paths.extend(std::env::split_paths(&path_var));

    let mut child = Command::new("bash")
        .arg(".guide.sh")
        .current_dir(&dir)
        .env("PATH", std::env::join_paths(paths).unwrap())
        .env_remove("DATABASE_URL")
        .env_remove("BLOK_JWT_SECRET")
        .env_remove("BLOK_DEV_WATCH")
        .env("BLOK_NO_UPDATE_CHECK", "1")
        .stdin(Stdio::null())
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .process_group(0)
        .spawn()
        .unwrap();
    let pgid = child.id();
    let deadline = Instant::now() + GUIDE_TIMEOUT;
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break Some(status);
        }
        if Instant::now() > deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    // Whatever the guide left running (a server it backgrounded, its workers) goes too: the
    // guide's own process group, named after `--` so `kill` never reads it as a signal.
    if pgid > 1 {
        let _ = Command::new("kill")
            .args(["-s", "TERM", "--", &format!("-{pgid}")])
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.wait();
    let output = std::fs::read_to_string(&log_path).unwrap_or_default();
    match status {
        Some(status) if status.success() => {
            println!("{output}");
            let _ = std::fs::remove_dir_all(&dir);
        }
        Some(status) => panic!(
            "docs/guides/{name}.md failed ({status}) in {}:\n{output}",
            dir.display()
        ),
        None => panic!(
            "docs/guides/{name}.md took more than {GUIDE_TIMEOUT:?} in {}:\n{output}",
            dir.display()
        ),
    }
}

#[test]
fn guides_are_all_tested_and_indexed() {
    let index = std::fs::read_to_string(guides_dir().join("README.md")).unwrap();
    let mut found: Vec<String> = std::fs::read_dir(guides_dir())
        .unwrap()
        .filter_map(|entry| {
            let name = entry.unwrap().file_name().into_string().unwrap();
            let stem = name.strip_suffix(".md")?;
            (stem != "README").then(|| stem.to_string())
        })
        .collect();
    found.sort();
    let all = || GUIDES.iter().chain(HOST_GUIDES);
    let mut listed: Vec<String> = all().map(|g| (*g).to_string()).collect();
    listed.sort();
    assert_eq!(found, listed, "docs/guides/*.md and GUIDES differ");
    for guide in all() {
        assert!(
            index.contains(&format!("({guide}.md)")),
            "docs/guides/README.md does not link {guide}.md"
        );
    }
}

#[test]
fn a_file_block_and_a_shell_step_become_one_script() {
    let md = "# T\n\n```json file=a/b.json\n{\"x\": 1}\n```\n\n```bash\nnot run\n```\n\n````bash guide-test\ncurl 127.0.0.1:3000 && blokctl dev --port 3000\n````\n";
    let (script, steps) = guide_script("t", md, 4567).unwrap();
    assert_eq!(steps, 2);
    assert!(
        script
            .contains("cat > 'a/b.json' <<'BLOK_GUIDE_FILE_END'\n{\"x\": 1}\nBLOK_GUIDE_FILE_END")
    );
    assert!(script.contains("curl 127.0.0.1:4567 && blokctl dev --port 4567"));
    assert!(!script.contains("not run"));
    assert!(script.contains("echo '--- t.md:11'"));
    let (script, _) = guide_script("t", "```bash guide-server\nblokctl dev\n```\n", 4567).unwrap();
    assert!(script.contains("blokctl dev --port 4567 > .guide-server.log 2>&1 &\ncurl"));
}

macro_rules! guide_tests {
    ($($test:ident => $name:literal),* $(,)?) => {
        $(
            #[test]
            fn $test() {
                run_guide($name);
            }
        )*
    };
}

guide_tests! {
    guide_workflows => "workflows",
    guide_catalog => "catalog",
    guide_testing => "testing",
    guide_connections => "connections",
    guide_blok_cloud => "blok-cloud",
    guide_pipelines => "pipelines",
    guide_auth => "auth",
    guide_auth_tenants => "auth-tenants",
    guide_database => "database",
    guide_queues => "queues",
    guide_mail => "mail",
    guide_storage => "storage",
    guide_webhooks => "webhooks",
    guide_teams => "teams",
    guide_billing => "billing",
    guide_deploy => "deploy",
    guide_observability => "observability",
    guide_own_observability => "own-observability",
    guide_languages => "languages",
    guide_streaming => "streaming",
    guide_two_way_requests => "two-way-requests",
    guide_outside_services => "outside-services",
    guide_customer_connections => "customer-connections",
    guide_connected_accounts => "connected-accounts",
    guide_live_routes => "live-routes",
    guide_streamed_answers => "streamed-answers",
    guide_studio => "studio",
    guide_studio_workflows => "studio-workflows",
    guide_studio_api => "studio-api",
    guide_channel_triggers => "channel-triggers",
    guide_failed_runs => "failed-runs",
    guide_releases => "releases",
    guide_ai_costs => "ai-costs",
    guide_evaluating_ai => "evaluating-ai",
    guide_request_limits => "request-limits",
    guide_mcp => "mcp",
    guide_building_with_agents => "building-with-agents",
    guide_forms => "forms",
    guide_modular_projects => "modular-projects",
    guide_edge => "edge",
    guide_objects => "objects",
    guide_oidc_provider => "oidc-provider",
    guide_social_sign_in => "social-sign-in",
    guide_query_builders => "query-builders",
    guide_realtime => "realtime",
    guide_socketio => "socketio",
    guide_stopping_runs => "stopping-runs",
    guide_pausing => "pausing",
    guide_storing_nothing => "storing-nothing",
    guide_finding_runs => "finding-runs",
    guide_time_limits => "time-limits",
    guide_running_again => "running-again",
    guide_approvals => "approvals",
    guide_agents => "agents",
    guide_import_n8n => "import-n8n",
    guide_studio_dashboards => "studio-dashboards",
}

/// The first page a new developer follows, beside the guides' folder.
#[test]
fn guide_getting_started() {
    run_guide("../getting-started");
}

/// The guides teach the file names `blokctl doctor --workflows` asks for (rule 2 of the modular
/// projects guide): a workflow's `name` is its folder.
#[test]
fn the_workflows_of_the_guides_are_named_by_their_path() {
    for guide in GUIDES.iter().chain(HOST_GUIDES) {
        let markdown = std::fs::read_to_string(guides_dir().join(format!("{guide}.md"))).unwrap();
        for block in fenced_blocks(&markdown) {
            let Some(path) = attr(&block.info, "file") else {
                continue;
            };
            // A project of services keeps its workflows under services/<name>/.
            let Some(rest) = path.strip_prefix("workflows/v1/") else {
                continue;
            };
            let Ok(file) = serde_json::from_str::<serde_json::Value>(&block.body) else {
                continue;
            };
            if file.get("trigger").is_none() && file.get("steps").is_none() {
                continue;
            }
            let folder = rest.rsplit_once('/').map_or(rest, |(folder, _)| folder);
            assert_eq!(file["name"], folder, "{guide}.md:{}: {path}", block.line);
        }
    }
}

#[test]
#[ignore = "installs packages and systemd services on this machine"]
fn guide_vps() {
    run_guide("vps");
}
