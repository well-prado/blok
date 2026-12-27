//! `blokctl studio` (BLOK-459): one command opens the project's Studio, joins the `dev` that already
//! runs, and never shows the key to other users of the machine.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_blokctl");

struct Project {
    root: PathBuf,
    running: Option<Child>,
}

impl Drop for Project {
    fn drop(&mut self) {
        self.stop();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Project {
    /// A project, and a browser that only notes the addresses it is given.
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("blok-open-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let config = r#"{ "name": "shop", "version": "1.0.0", "runtimes": {} }"#;
        std::fs::write(root.join("blok.json"), config).unwrap();
        let browser = root.join("browser.sh");
        let script = format!("#!/bin/sh\necho \"$1\" >> {}/opened\n", root.display());
        std::fs::write(&browser, script).unwrap();
        std::fs::set_permissions(&browser, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self {
            root,
            running: None,
        }
    }

    fn studio(&self, args: &[&str]) -> Command {
        let mut command = Command::new(BIN);
        command.current_dir(&self.root).arg("studio").args(args);
        command.env("BROWSER", self.root.join("browser.sh"));
        command
    }

    /// Starts it and waits until it opened the browser. On a port of its own: the tests here run
    /// side by side and would find the same one free.
    fn start(&mut self) -> String {
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port().to_string();
        drop(free);
        let mut studio = self.studio(&["--port", &port]);
        let quiet = studio.stderr(Stdio::null()).spawn().unwrap();
        self.running = Some(quiet);
        self.opened(1)
    }

    /// The `nth` address the browser was given.
    fn opened(&self, nth: usize) -> String {
        let until = Instant::now() + Duration::from_secs(60);
        loop {
            let opened = std::fs::read_to_string(self.root.join("opened")).unwrap_or_default();
            if let Some(address) = opened.lines().nth(nth - 1) {
                return address.to_owned();
            }
            assert!(Instant::now() < until, "the browser was not opened");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn kept(&self) -> Value {
        let kept = std::fs::read_to_string(self.root.join(".blok/studio.secret.json"));
        serde_json::from_str(&kept.unwrap()).unwrap()
    }

    fn stop(&mut self) {
        if let Some(mut child) = self.running.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn client() -> reqwest::Client {
    let client = reqwest::Client::builder().no_proxy();
    let stay = reqwest::redirect::Policy::none();
    client.redirect(stay).build().unwrap()
}

/// Where an address sends the browser.
async fn sent_to(address: &str) -> String {
    let answer = client().get(address).send().await.unwrap();
    assert_eq!(answer.status(), 303, "{address}");
    answer.headers()["location"].to_str().unwrap().to_owned()
}

fn printed(output: &Output) -> String {
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout.clone()).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn one_command_opens_studio_and_the_next_one_joins_it() {
    let mut project = Project::new("join");
    let opened = project.start();
    let kept = project.kept();
    let (key, base) = (kept["key"].as_str().unwrap(), kept["url"].as_str().unwrap());
    assert!(
        opened.starts_with(&format!("{base}/__blok/open/")),
        "{opened}"
    );
    assert!(!opened.contains(key), "the browser's arguments are public");

    // The ticket gives the key once.
    let with_key = format!("/__blok/studio#key={key}");
    assert_eq!(sent_to(&opened).await, with_key);
    assert_eq!(sent_to(&opened).await, "/__blok/studio");
    let asked = client().post(format!("{base}/__blok/open")).send().await;
    assert_eq!(asked.unwrap().status(), 403, "a ticket asks for the key");

    let joined = printed(&project.studio(&["--no-open"]).output().unwrap());
    assert!(joined.contains(&format!("{base}{with_key}")), "{joined}");
    printed(&project.studio(&[]).output().unwrap());
    assert_eq!(sent_to(&project.opened(2)).await, with_key);
    assert_eq!(project.kept(), kept, "the one that runs keeps its key");
}

/// The file a `dev` left names a port, and somebody else may be there by now.
#[tokio::test(flavor = "multi_thread")]
async fn a_dev_that_ended_is_not_joined_nor_its_key_sent_to_who_took_its_port() {
    use std::io::{Read as _, Write as _};
    let mut project = Project::new("stale");
    let other = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", other.local_addr().unwrap());
    let heard = std::thread::spawn(move || {
        let (mut socket, _) = other.accept().unwrap();
        let mut request = [0_u8; 4096];
        let read = socket.read(&mut request).unwrap();
        let body = r#"{"api":1,"instance":"somebody-else"}"#;
        let head = "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length:";
        write!(socket, "{head} {}\r\n\r\n{body}", body.len()).unwrap();
        String::from_utf8_lossy(&request[..read]).into_owned()
    });
    std::fs::create_dir_all(project.root.join(".blok")).unwrap();
    let left = json!({ "key": "the-old-key", "url": base });
    let file = project.root.join(".blok/studio.secret.json");
    std::fs::write(file, left.to_string()).unwrap();

    let opened = project.start();
    assert!(!opened.starts_with(&base), "{opened}");
    assert!(!heard.join().unwrap().contains("the-old-key"));
}

#[test]
fn a_folder_with_no_project_says_how_to_make_one() {
    let empty = std::env::temp_dir().join(format!("blok-open-none-{}", std::process::id()));
    std::fs::create_dir_all(&empty).unwrap();
    let output = Command::new(BIN).current_dir(&empty).arg("studio").output();
    let output = output.unwrap();
    let said = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(!output.status.success());
    assert!(
        said.contains("has no blok.json") && said.contains("init my-app"),
        "{said}"
    );
    assert_eq!(files_in(&empty), 0, "it writes nothing there");
    let _ = std::fs::remove_dir_all(&empty);
}

fn files_in(dir: &Path) -> usize {
    std::fs::read_dir(dir).unwrap().count()
}
