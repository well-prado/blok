//! BLOK-248: an app that signs its sessions with one key while the server checks them with
//! another lets everyone sign in and no one in. `serve` refuses to start, `doctor` warns.
#![allow(clippy::unwrap_used)]

use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const SERVER: &str = "server-secret-0123456789abcdef-0123456789";
const OTHER: &str = "another-secret-0123456789abcdef-012345678";

fn blokctl(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_blokctl"));
    cmd.arg("--cwd").arg(dir).args(args);
    for name in ["DATABASE_URL", "BLOK_JWT_SECRET", "BLOK_CONNECTIONS_JSON"] {
        cmd.env_remove(name);
    }
    cmd.envs(env.iter().copied()).stdin(Stdio::null());
    cmd
}

fn run(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> (bool, String) {
    let Output {
        status,
        stdout,
        stderr,
    } = blokctl(dir, args, env).output().unwrap();
    let text = [stdout, stderr].map(|b| String::from_utf8_lossy(&b).into_owned());
    (status.success(), text.concat())
}

/// Whether `serve` with `env` answers `/health`; `Err` with its output when it exits instead.
fn serves(dir: &Path, env: &[(&str, &str)]) -> Result<(), String> {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let log = dir.join("serve.log");
    let mut child = blokctl(
        dir,
        &["serve", "--host", "127.0.0.1", "--port", &port.to_string()],
        env,
    )
    .stdout(Stdio::null())
    .stderr(std::fs::File::create(&log).unwrap())
    .spawn()
    .unwrap();
    let deadline = Instant::now() + Duration::from_mins(1);
    let out = loop {
        if child.try_wait().unwrap().is_some() {
            break Err(std::fs::read_to_string(&log).unwrap());
        }
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            break Ok(());
        }
        assert!(Instant::now() < deadline, "serve neither started nor ended");
        std::thread::sleep(Duration::from_millis(100));
    };
    let _ = child.kill();
    let _ = child.wait();
    out
}

#[test]
fn serve_refuses_an_app_that_signs_sessions_it_would_refuse() {
    let dir = std::env::temp_dir().join(format!("blok-session-keys-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for args in [
        &["init", ".", "--runtimes", "runtime.nodejs"][..],
        &["add", "block", "@blok/auth", "--db", "sql"],
    ] {
        let (ok, out) = run(&dir, args, &[]);
        assert!(ok, "{out}");
    }
    let server = ("BLOK_JWT_SECRET", SERVER);
    let split = [server, ("BLOK_CONN_JWT__SECRET", OTHER)];
    let said = serves(&dir, &split).unwrap_err();
    assert!(said.contains("BLOK_CONN_JWT__SECRET"), "{said}");
    assert!(!said.contains(OTHER) && !said.contains(SERVER), "{said}");
    let (ok, doctor) = run(&dir, &["doctor"], &split);
    assert!(
        ok && doctor.contains("Warning: Connection \"jwt\""),
        "{doctor}"
    );

    // One key, the same key twice, and an old key the server still accepts all start.
    serves(&dir, &[server]).unwrap();
    serves(&dir, &[server, ("BLOK_CONN_JWT__SECRET", SERVER)]).unwrap();
    let rotating = ("BLOK_JWT_PREVIOUS_SECRETS", OTHER);
    serves(&dir, &[split[0], split[1], rotating]).unwrap();
    let (_, doctor) = run(&dir, &["doctor"], &[server]);
    assert!(!doctor.contains("Warning: Connection"), "{doctor}");
    let _ = std::fs::remove_dir_all(&dir);
}
