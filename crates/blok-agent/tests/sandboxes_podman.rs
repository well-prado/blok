//! Sandboxes on real Podman and gVisor: `cargo test -p blok-agent --test sandboxes_podman -- --ignored`,
//! as root, on a host with gVisor and an image with Node.js named by
//! `BLOK_TEST_SANDBOX_IMAGE` (`scripts/resilience/sandboxes-podman.sh`). With
//! `BLOK_TEST_SANDBOX_INTERNET` set, one must also reach the internet. What someone else's code may reach is tried from inside.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use blok_agent::sandbox::{
    Metadata, PodmanSandboxes, Sandboxes, Store, load_firewall, write_back_early,
};
use blok_cloud_core::sandbox::{SandboxReason, SandboxReport, SandboxSpec, SandboxState};
use blok_cloud_core::sandbox::{
    SandboxTarget, sandbox_address, sandbox_gateway, sandbox_interface,
};

#[path = "common/sandboxes.rs"]
mod control;
use control::{FakeControl, spec};

/// Answers `open` or `closed` for each `host:port` of its arguments, then waits when told to.
const REACH: &str = r#"
const net = require("net");
const one = (to) => new Promise((done) => {
  const at = to.lastIndexOf(":");
  const s = net.connect({ host: to.slice(0, at), port: +to.slice(at + 1) });
  const end = (r) => { s.destroy(); done(to + " " + r); };
  s.setTimeout(2000, () => end("closed"));
  s.on("connect", () => end("open")).on("error", () => end("closed"));
});
Promise.all(process.argv.slice(1).map(one)).then((r) => console.log(r.join("\n")));
"#;

/// Counts in memory; `/env` read again after every pause says which run it is.
const COUNTER: &str = r#"
require("http").createServer((_, r) => r.end("hi")).listen(8080, "0.0.0.0");
let n = 0, last = Date.now(), run = "";
setInterval(async () => {
  n += 1;
  const gap = Date.now() - last; last = Date.now();
  if (gap > 1000 || !run) {
    const env = await (await fetch(process.env.BLOK_SANDBOX_METADATA_URL + "/env")).json();
    run = env.RUN; console.log("run", run, "n", n);
    if (run === "third") process.exit(n > 20 ? 42 : 1);
  }
}, 20);
"#;

const WHOAMI: &str = r#"
const fs = require("fs");
const caps = /CapEff:\s*(\S+)/.exec(fs.readFileSync("/proc/self/status", "utf8"))[1];
console.log("caps", caps);
console.log("secret", process.env.TOKEN ?? "none", process.env.HTTPS_PROXY ?? "no proxy");
"#;

const FILL: &str = r#"
const fs = require("fs"); const mb = Buffer.alloc(1 << 20, 1); let n = 0;
try { for (; n < 1024; n++) fs.appendFileSync("/usr/big", mb); } catch (e) { console.log(e.code, n); }
process.exit(n < 1024 ? 0 : 1);
"#;

const EAT: &str = "const a = []; for (;;) a.push(Buffer.alloc(16 << 20, 1));";

fn node(id: &str, script: &str, args: &[String]) -> SandboxSpec {
    let mut one = spec(id, SandboxTarget::Running, 1);
    one.image = std::env::var("BLOK_TEST_SANDBOX_IMAGE").expect("BLOK_TEST_SANDBOX_IMAGE");
    let mut command = ["node", "-e", script].map(str::to_owned).to_vec();
    command.extend_from_slice(args);
    one.command = Some(command);
    one
}

fn text(report: &SandboxReport) -> String {
    let lines: Vec<&str> = report.lines.iter().map(|l| l.text.as_str()).collect();
    lines.join("\n")
}

fn podman(args: &[&str]) -> String {
    let out = Command::new("podman").args(args).output().unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

struct Bed {
    control: Arc<FakeControl>,
    agent: Arc<Sandboxes>,
    wanted: Vec<SandboxSpec>,
    folder: tempfile::TempDir,
}

impl Bed {
    async fn new(allow: &[String]) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::new(folder.path().join("sandboxes")).unwrap();
        load_firewall(&store, allow).await.unwrap();
        write_back_early();
        let host = PodmanSandboxes::new(store.clone(), folder.path().join("run"));
        let host = Arc::new(host.await.unwrap().keep_images());
        let (control, metadata) = (Arc::new(FakeControl::default()), Metadata::default());
        metadata.clone().serve().await.unwrap();
        let agent = Sandboxes::new(host, store, control.clone(), metadata);
        tokio::spawn(Arc::clone(&agent).run());
        Self {
            control,
            agent,
            wanted: Vec::new(),
            folder,
        }
    }

    fn want(&mut self, one: SandboxSpec) {
        self.wanted.retain(|s| s.id != one.id);
        self.wanted.push(one);
        self.control.want(self.wanted.clone());
    }

    async fn until(&self, id: &str, state: SandboxState) -> SandboxReport {
        self.control.reported(id, state).await.unwrap()
    }

    /// Changes what is wanted of `id`; answers how long that took to be so.
    async fn turn(&mut self, id: &str, target: SandboxTarget, run: &str) -> Duration {
        let mut one = self.wanted.iter().find(|s| s.id == id).unwrap().clone();
        one.target = target;
        one.epoch += 1;
        one.metadata.insert("RUN".into(), run.into());
        self.control.forget();
        let since = Instant::now();
        self.want(one);
        let state = match target {
            SandboxTarget::Running => SandboxState::Running,
            SandboxTarget::Frozen => SandboxState::Frozen,
            SandboxTarget::Removed => SandboxState::Removed,
        };
        let report = self.until(id, state).await;
        if target != SandboxTarget::Removed {
            assert_eq!(report.error, None);
        }
        since.elapsed()
    }
}

/// A test that fails leaves nothing running either.
impl Drop for Bed {
    fn drop(&mut self) {
        for one in &self.wanted {
            podman(&["rm", "--force", "--ignore", "--time=0", &one.id]);
            podman(&["network", "rm", "--force", &one.id]);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs root, Podman, gVisor and nftables"]
async fn someone_elses_code_is_closed_in_and_comes_back() {
    // Ports of the host: one opened on purpose, one not.
    let open = tokio::net::TcpListener::bind("0.0.0.0:0").await.unwrap();
    let shut = tokio::net::TcpListener::bind("0.0.0.0:0").await.unwrap();
    let (open, shut) = (
        open.local_addr().unwrap().port(),
        shut.local_addr().unwrap().port(),
    );
    let mut bed = Bed::new(&[format!("10.92.0.0/16:{open}")]).await;

    let mut counter = node("counter", COUNTER, &[]);
    counter.metadata.insert("RUN".into(), "first".into());
    leave_a_bridge(0);
    bed.want(counter);
    bed.until("counter", SandboxState::Running).await;
    tokio::time::sleep(Duration::from_millis(1_500)).await;

    let me = sandbox_gateway(1);
    let reach = [
        format!("{me}:9180"),
        format!("{me}:{open}"),
        format!("{me}:{shut}"),
        format!("{me}:22"),
        format!("{}:8080", sandbox_address(0)),
        format!("{}:9180", sandbox_gateway(0)),
        "169.254.169.254:80".into(),
        "168.63.129.16:80".into(),
        "1.1.1.1:443".into(),
    ];
    bed.want(node("reach", REACH, &reach));
    let reached = text(&bed.until("reach", SandboxState::Exited).await);
    println!("{reached}");
    for (to, is) in reach.iter().zip([true, true, false, false, false]) {
        let line = format!("{to} {}", if is { "open" } else { "closed" });
        assert!(reached.contains(&line), "{line} in\n{reached}");
    }
    assert!(reached.contains("169.254.169.254:80 closed"), "{reached}");
    if std::env::var_os("BLOK_TEST_SANDBOX_INTERNET").is_some() {
        assert!(reached.contains("1.1.1.1:443 open"), "{reached}");
    }
    assert!(reached.contains("168.63.129.16:80 closed"), "{reached}");

    ends(&mut bed).await;
    comes_back(&mut bed).await;
    leaves_nothing(&mut bed).await;
}

/// What a sandbox that did not go cleanly may leave: the bridge of its slot, up and with its address.
fn leave_a_bridge(slot: u16) {
    let (name, address) = (sandbox_interface(slot), sandbox_gateway(slot));
    for args in [
        format!("link add {name} type bridge"),
        format!("address add {address}/30 dev {name}"),
        format!("link set {name} up"),
        "link add blktest0 type veth peer name blktest1".into(),
        format!("link set blktest0 master {name}"),
    ] {
        let done = Command::new("ip").args(args.split(' ')).status().unwrap();
        assert!(done.success(), "ip {args}");
    }
}

/// The limits, and every way to end but by itself.
async fn ends(bed: &mut Bed) {
    bed.want(node("whoami", WHOAMI, &[]));
    let who = text(&bed.until("whoami", SandboxState::Exited).await);
    assert!(who.contains("caps 0000000000000000"), "{who}");
    assert!(who.contains("no proxy"), "{who}");

    // Four times as much as its memory, and again: what is not yet on the disk must not end it.
    for n in 0..12 {
        let id = format!("fill{n}");
        let mut fill = node(&id, FILL, &[]);
        fill.mem_mb = 256;
        bed.want(fill);
        let fill = bed.until(&id, SandboxState::Exited).await;
        assert_eq!(fill.exit_code, Some(0), "{}", text(&fill));
        assert!(text(&fill).contains("ENOSPC"), "{}", text(&fill));
    }

    bed.want(node("eat", EAT, &[]));
    let eat = bed.until("eat", SandboxState::Failed).await;
    assert_eq!(eat.reason, Some(SandboxReason::OutOfMemory));

    let mut slow = node("slow", "setInterval(() => {}, 1000)", &[]);
    slow.timeout_secs = Some(2);
    bed.want(slow);
    let slow = bed.until("slow", SandboxState::Failed).await;
    assert_eq!(slow.reason, Some(SandboxReason::TimedOut));

    let mut none = node("none", "", &[]);
    none.image = "localhost/no-such-image:1".into();
    bed.want(none);
    bed.until("none", SandboxState::Failed).await;
}

/// The same process, twice, with its memory and what it is told to do next.
async fn comes_back(bed: &mut Bed) {
    for run in ["second", "third"] {
        let froze = bed.turn("counter", SandboxTarget::Frozen, run).await;
        tokio::time::sleep(Duration::from_millis(1_500)).await;
        let back = bed.turn("counter", SandboxTarget::Running, run).await;
        println!("froze in {froze:?}, back in {back:?}");
        if run == "second" {
            tokio::time::sleep(Duration::from_millis(1_500)).await;
            let log = bed.agent.logs("counter", 10).unwrap();
            assert!(log.iter().any(|l| l.text.contains("run second")), "{log:?}");
        }
    }
    let end = bed.until("counter", SandboxState::Exited).await;
    assert_eq!(end.exit_code, Some(42), "{}", text(&end));
}

/// systemd ends what is left in a service's group when it restarts: the sandbox must be in another.
fn outlives_the_agent(id: &str) {
    if !std::path::Path::new("/run/systemd/system").exists() {
        return;
    }
    let mine = std::fs::read_to_string("/proc/self/cgroup").unwrap();
    let pids = "{{.State.Pid}} {{.State.ConmonPid}}";
    for pid in podman(&["inspect", "--format", pids, id]).split_whitespace() {
        let group = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).unwrap();
        println!("process {pid} of {id} in {}", group.trim());
        assert_ne!(group, mine, "process {pid} of {id}");
    }
}

async fn leaves_nothing(bed: &mut Bed) {
    // One whose folder is gone still goes.
    bed.want(node("orphan", "setInterval(() => {}, 1000)", &[]));
    bed.until("orphan", SandboxState::Running).await;
    outlives_the_agent("orphan");
    std::fs::remove_dir_all(bed.folder.path().join("sandboxes/orphan")).unwrap();
    let ids: Vec<String> = bed.wanted.iter().map(|s| s.id.clone()).collect();
    for id in &ids {
        bed.turn(id, SandboxTarget::Removed, "").await;
    }
    let names = podman(&["ps", "--all", "--format", "{{.Names}}"]);
    let networks = podman(&["network", "ls", "--format", "{{.Name}}"]);
    for id in &ids {
        assert!(!names.lines().any(|n| n == id), "{id} in {names}");
        assert!(!networks.lines().any(|n| n == id), "{id} in {networks}");
        assert!(!bed.folder.path().join("sandboxes").join(id).exists());
    }
    for link in std::fs::read_dir("/sys/class/net").unwrap() {
        let link = link.unwrap().file_name();
        let name = link.to_string_lossy();
        assert!(
            !name.starts_with("blksb") && !name.starts_with("blktest"),
            "{name}"
        );
    }
}
