//! `blokctl new <app> --blueprint <name>` and `blokctl blueprints list|show`: every official
//! blueprint makes an app that `blokctl check` passes, with its blocks, resources, page app,
//! observability and deploy files; a catalog blueprint brings its own files; a bad blueprint is
//! refused before anything is written; the saas page app, served by `blokctl dev` (port 3191), signs
//! in a user with TOTP on and clears an optional field an edit form leaves empty.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines
)]

use std::path::{Path, PathBuf};

use blok_cli::{Cli, execute_cli};
use blok_domain::{BlokError, HostOs};
use blok_engine::FakeBinaryProbe;
use clap::Parser;
use serde_json::{Value, json};

fn fresh_dir(label: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("blok-blueprint-e2e-{label}-{nanos}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn run(dir: &Path, args: &[&str]) -> Result<String, BlokError> {
    let probe = FakeBinaryProbe::new(HostOs::MacOs)
        .with_binary("node", "22.0.0")
        .with_binary("bun", "1.4.5");
    let mut full = vec!["blokctl"];
    full.extend_from_slice(args);
    execute_cli(Cli::parse_from(full), dir, &probe).await
}

fn read_json(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[tokio::test]
async fn every_official_blueprint_makes_an_app_that_checks() {
    let base = fresh_dir("official");
    let list = run(&base, &["blueprints", "list"]).await.unwrap();
    for name in ["api", "saas", "internal-tool", "event-pipeline"] {
        assert!(list.contains(&format!("{name}@1.0.0")), "{list}");
        let app = format!("{name}-app");
        let out = run(&base, &["new", &app, "--blueprint", name])
            .await
            .unwrap();
        assert!(out.contains("every workflow checks"), "{name}: {out}");
        let dir = base.join(&app);
        assert!(
            !dir.join("workflows/v1/hello").exists(),
            "{name} keeps the starter"
        );
        assert!(dir.join("blocks/auth.block.json").is_file(), "{name}");
        assert!(dir.join("workflows/v1/auth/signup/signup.json").is_file());
        let lock = read_json(&dir.join("blok.lock"));
        assert_eq!(lock["blueprints"][name]["version"], "1.0.0", "{lock}");
        assert!(run(&dir, &["doctor"]).await.is_ok(), "{name}: doctor");
    }
    let saas = base.join("saas-app");
    // The blocks' own migrations (ADR 0044) come first: the resource takes the next number.
    let migrations: Vec<String> = std::fs::read_dir(saas.join("migrations"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        migrations
            .iter()
            .any(|m| m.ends_with("_create_projects.sql")),
        "{migrations:?}"
    );
    // BLOK-701: untyped, the sign-in pages failed `tsc`. BLOK-699: the first page leads on.
    let types = std::fs::read_to_string(saas.join(".blok/pages.d.ts")).unwrap();
    for page in ["Login", "Signup"] {
        let typed = format!("\"Auth/{page}\": {{ returnTo: string; title: string }}");
        assert!(types.contains(&typed), "{types}");
    }
    let first = std::fs::read_to_string(saas.join("client/src/pages/Home.tsx")).unwrap();
    assert!(first.contains("href=\"/app/projects\""), "{first}");
    for file in [
        "queries/projects/update.sql",
        "schemas/projects.json",
        "workflows/v1/projects/delete/delete.json",
        "client/package.json",
        "observability/docker-compose.yml",
        "deploy/cloudrun/service.yaml",
        "Dockerfile",
    ] {
        assert!(saas.join(file).is_file(), "saas lacks {file}");
    }
    let mail = read_json(&saas.join("blocks/mail.block.json"));
    assert_eq!(mail["adapter"], "resend", "{mail}");
}

#[tokio::test]
async fn show_tells_what_a_blueprint_makes() {
    let out = run(&fresh_dir("show"), &["blueprints", "show", "saas"])
        .await
        .unwrap();
    assert!(out.contains("@blok/billing"), "{out}");
    assert!(out.contains("projects (name:string"), "{out}");
    assert!(out.contains("page app:      yes"), "{out}");
}

#[tokio::test]
async fn resource_routes_are_typed_and_owned_by_the_signed_in_user() {
    let base = fresh_dir("resource");
    run(&base, &["new", "notes", "--blueprint", "api"])
        .await
        .unwrap();
    let dir = base.join("notes");
    let get = read_json(&dir.join("workflows/v1/notes/get/get.json"));
    assert_eq!(get["trigger"]["http"]["auth"]["mode"], "required");
    assert_eq!(get["trigger"]["http"]["errors"]["not_found"], 404);
    assert_eq!(
        get["steps"][0]["inputs"]["params"]["owner"],
        "${auth.subject}"
    );
    let create = read_json(&dir.join("workflows/v1/notes/create/create.json"));
    assert_eq!(create["trigger"]["http"]["status"], 201);
    assert_eq!(create["steps"][0]["node"], "id/uuid@1");
    let list = read_json(&dir.join("workflows/v1/notes/list/list.json"));
    assert_eq!(list["steps"][2]["node"], "data/page@1");
    assert_eq!(list["trigger"]["http"]["errors"]["invalid_cursor"], 400);
    assert!(!dir.join("nodes/v1/ids").exists());
    let insert = std::fs::read_to_string(dir.join("queries/notes/create.sql")).unwrap();
    assert!(insert.contains("CAST(:pinned AS INTEGER)"), "{insert}");
    // The block migrations come first, so the table's number follows how many the blocks have.
    let table = std::fs::read_dir(dir.join("migrations"))
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.to_string_lossy().ends_with("_create_notes.sql"))
        .expect("a create_notes migration");
    let table = std::fs::read_to_string(table).unwrap();
    assert!(table.contains("title TEXT NOT NULL"), "{table}");
    assert!(table.contains("body TEXT,"), "{table}");
    let openapi = run(&dir, &["openapi"]).await.unwrap();
    assert!(openapi.contains("/notes/{id}"), "{openapi}");
}

/// A catalog with one blueprint, `crm`: a resource, an env name and a file of its own.
fn write_catalog(root: &Path, fields: &Value) {
    let dir = root.join("blueprints/crm");
    std::fs::create_dir_all(dir.join("files/templates")).unwrap();
    std::fs::write(dir.join("files/templates/welcome.txt"), "Hi {{name}}\n").unwrap();
    let blueprint = json!({
        "blueprint": 1, "name": "crm", "version": "0.2.0",
        "description": "Contacts and deals.",
        "runtimes": ["runtime.nodejs"],
        "blocks": ["@blok/auth"],
        "resources": [{ "name": "contacts", "fields": fields }],
        "env": ["BLOK_PUBLIC_APP_NAME"],
        "setup": ["Import your contacts."]
    });
    std::fs::write(dir.join("blueprint.json"), blueprint.to_string()).unwrap();
    let index = json!({ "blueprints": [{
        "name": "crm", "version": "0.2.0", "description": "Contacts and deals.",
        "path": "blueprints/crm"
    }] });
    std::fs::write(root.join("index.json"), index.to_string()).unwrap();
}

#[tokio::test]
async fn a_catalog_blueprint_brings_its_own_files() {
    let (base, catalog) = (fresh_dir("catalog"), fresh_dir("catalog-src"));
    write_catalog(
        &catalog,
        &json!(["name:string", "email:string", "score:integer?"]),
    );
    let from = catalog.to_str().unwrap();
    let list = run(&base, &["blueprints", "list", "--from", from])
        .await
        .unwrap();
    assert!(list.contains("crm@0.2.0"), "{list}");
    let out = run(&base, &["new", "crm", "--blueprint", "crm", "--from", from])
        .await
        .unwrap();
    assert!(out.contains("every workflow checks"), "{out}");
    assert!(out.contains("Next: Import your contacts."), "{out}");
    let dir = base.join("crm");
    assert!(dir.join("templates/welcome.txt").is_file());
    assert!(dir.join("workflows/v1/contacts/list/list.json").is_file());
    let project = read_json(&dir.join("blok.json"));
    assert_eq!(project["env"], json!(["BLOK_PUBLIC_APP_NAME"]));
    let lock = read_json(&dir.join("blok.lock"));
    assert_eq!(lock["blueprints"]["crm"]["source"], from);
}

#[tokio::test]
async fn a_bad_blueprint_is_refused() {
    let (base, catalog) = (fresh_dir("bad"), fresh_dir("bad-src"));
    write_catalog(&catalog, &json!(["id:string"]));
    let from = catalog.to_str().unwrap();
    let err = run(&base, &["new", "crm", "--blueprint", "crm", "--from", from])
        .await
        .unwrap_err();
    assert!(err.message.contains("id:string"), "{}", err.message);
    let err = run(&base, &["new", "x", "--blueprint", "nope", "--from", from])
        .await
        .unwrap_err();
    assert_eq!(err.code, "blueprint_not_found", "{}", err.message);
    let err = run(&base, &["new", "x"]).await.unwrap_err();
    assert!(err.message.contains("blueprint"), "{}", err.message);
}

#[tokio::test]
async fn new_node_and_workflow_still_work() {
    let base = fresh_dir("subcommands");
    run(&base, &["init", "."]).await.unwrap();
    let out = run(
        &base,
        &["new", "node", "shop/price@1", "--runtime", "runtime.nodejs"],
    )
    .await
    .unwrap();
    assert!(out.contains("shop/price@1"), "{out}");
}

/// `blokctl dev` on a generated app, its Vite not started (no `client/node_modules`).
struct Dev {
    child: std::process::Child,
    log: PathBuf,
    base: String,
}

impl Drop for Dev {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Dev {
    async fn start(dir: &Path, port: u16) -> Self {
        let log = dir.join("dev.log");
        let child = std::process::Command::new(env!("CARGO_BIN_EXE_blokctl"))
            .arg("--cwd")
            .arg(dir)
            .args(["dev", "--host", "127.0.0.1", "--port", &port.to_string()])
            .env_remove("DATABASE_URL")
            .env_remove("BLOK_DEV_WATCH")
            .stdout(std::process::Stdio::null())
            .stderr(std::fs::File::create(&log).unwrap())
            .spawn()
            .unwrap();
        let mut dev = Self {
            child,
            log,
            base: format!("http://127.0.0.1:{port}"),
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_mins(2);
        while std::time::Instant::now() < deadline {
            assert!(dev.child.try_wait().unwrap().is_none(), "{}", dev.log());
            let health = reqwest::get(format!("{}/health", dev.base)).await;
            if health.is_ok_and(|r| r.status().is_success()) {
                return dev;
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        panic!("blokctl dev never became healthy:\n{}", dev.log());
    }

    fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }
}

/// A browser on the page app: its cookies, and Inertia's headers on every visit.
struct Browser {
    http: reqwest::Client,
    base: String,
    cookies: std::collections::BTreeMap<String, String>,
}

impl Browser {
    fn new(base: &str) -> Self {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        Self {
            http,
            base: base.to_owned(),
            cookies: std::collections::BTreeMap::new(),
        }
    }

    /// An Inertia visit; answers the status, the `Location` header and the JSON body.
    async fn visit(
        &mut self,
        method: &str,
        path: &str,
        form: Option<Value>,
    ) -> (u16, String, Value) {
        let url = format!("{}{path}", self.base);
        let method = reqwest::Method::from_bytes(method.as_bytes()).unwrap();
        let cookie: Vec<String> = self
            .cookies
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        let mut req = self
            .http
            .request(method, &url)
            .header("X-Inertia", "true")
            .header("Accept", "text/html, application/xhtml+xml")
            .header("Origin", &self.base)
            .header("Cookie", cookie.join("; "));
        if let Some(form) = form {
            req = req.header("Referer", url.clone()).json(&form);
        }
        let res = req.send().await.unwrap();
        for line in res.headers().get_all("set-cookie") {
            let pair = line.to_str().unwrap().split(';').next().unwrap();
            let (name, value) = pair.split_once('=').unwrap();
            self.cookies.insert(name.to_owned(), value.to_owned());
        }
        let status = res.status().as_u16();
        let location = res
            .headers()
            .get("location")
            .map(|l| l.to_str().unwrap().to_owned())
            .unwrap_or_default();
        let body = res.json::<Value>().await.unwrap_or(Value::Null);
        (status, location, body)
    }

    /// Posts a form and follows the redirect back, as Inertia does; answers the page.
    async fn submit(&mut self, method: &str, path: &str, form: Value) -> (String, Value) {
        let (status, location, body) = self.visit(method, path, Some(form)).await;
        assert!(
            [302, 303].contains(&status),
            "{method} {path}: {status} {body}"
        );
        let (status, _, page) = self.visit("GET", &location, None).await;
        assert_eq!(status, 200, "GET {location}: {page}");
        (location, page)
    }
}

/// RFC 6238 (SHA-1, 6 digits, 30-second steps) of a base32 secret, `drift` steps from now.
fn totp(secret: &str, drift: i64) -> String {
    const ALPHABET: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let (mut bits, mut nbits, mut key) = (0u64, 0u32, Vec::new());
    for ch in secret.trim_end_matches('=').chars() {
        bits = (bits << 5) | ALPHABET.find(ch.to_ascii_uppercase()).unwrap() as u64;
        nbits += 5;
        if nbits >= 8 {
            nbits -= 8;
            key.push(((bits >> nbits) & 0xff) as u8);
        }
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let step = (i64::try_from(now / 30).unwrap() + drift).to_be_bytes();
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, &key);
    let mac = ring::hmac::sign(&key, &step);
    let mac = mac.as_ref();
    let at = usize::from(mac[mac.len() - 1] & 0x0f);
    let n = u32::from_be_bytes(mac[at..at + 4].try_into().unwrap()) & 0x7fff_ffff;
    format!("{:06}", n % 1_000_000)
}

/// BLOK-168 and BLOK-169 through the saas blueprint's page app, as a browser drives it: a user
/// with two-factor sign-in on is asked for the authenticator code on the sign-in form and signs
/// in with it, and an edit form that leaves an optional field empty clears it.
#[tokio::test]
async fn the_page_app_signs_in_with_a_totp_code_and_clears_an_emptied_field() {
    let base = fresh_dir("pages");
    run(&base, &["new", "shop", "--blueprint", "saas"])
        .await
        .unwrap();
    let app = base.join("shop");
    // Two-factor sign-in is an optional part of @blok/auth 3 (ADR 0044): the TOTP routes.
    let args = [
        "add",
        "block",
        "@blok/auth",
        "--db",
        "sql",
        "--with",
        "totp",
        "--force",
    ];
    run(&app, &args).await.unwrap();
    assert!(run(&app, &["check"]).await.is_ok());
    let dev = Dev::start(&app, 3191).await;
    let api = reqwest::Client::new();
    let account = json!({ "email": "ana@example.com", "password": "correct horse" });
    let signup: Value = api
        .post(format!("{}/auth/signup", dev.base))
        .json(&account)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bearer = format!("Bearer {}", signup["token"].as_str().expect("token"));
    let enrolled: Value = api
        .post(format!("{}/auth/totp/enroll", dev.base))
        .header("Authorization", &bearer)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let secret = enrolled["secret"]
        .as_str()
        .unwrap_or_else(|| panic!("{enrolled}"));
    let confirmed: Value = api
        .post(format!("{}/auth/totp/confirm", dev.base))
        .header("Authorization", &bearer)
        .json(&json!({ "code": totp(secret, 0) }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(confirmed["enabled"], true, "{confirmed}");

    let mut browser = Browser::new(&dev.base);
    // Without the code: back to the form, which now asks for it.
    let (back, page) = browser.submit("POST", "/login", account.clone()).await;
    assert_eq!(back, "/login");
    assert_eq!(page["component"], "Auth/Login", "{page}");
    let asked = page["props"]["errors"]["totpCode"]
        .as_str()
        .unwrap_or_default();
    assert!(asked.contains("authenticator"), "{page}");
    assert!(
        !browser.cookies.contains_key("blok_session"),
        "{:?}",
        browser.cookies
    );
    // A wrong code is refused on the same field.
    let mut wrong = account.clone();
    wrong["totpCode"] = json!("000000");
    let (_, page) = browser.submit("POST", "/login", wrong).await;
    assert!(page["props"]["errors"]["totpCode"].is_string(), "{page}");
    // With the code (the next step's: the confirmed one is spent), the session is open.
    let mut with_code = account.clone();
    with_code["totpCode"] = json!(totp(secret, 1));
    let (home, page) = browser.submit("POST", "/login", with_code).await;
    assert_eq!(home, "/app/projects", "{page}\n{}", dev.log());
    assert_eq!(page["component"], "Projects/Index", "{page}");
    assert!(browser.cookies["blok_session"].len() > 20);

    // BLOK-169: a yes/no saved, then left empty on the edit form, is cleared.
    let form = json!({ "name": "Roof", "description": "Fix it", "archived": "true" });
    let (_, page) = browser.submit("POST", "/app/projects", form).await;
    let row = &page["props"]["projects"][0];
    assert_eq!(row["archived"], 1, "{page}");
    let id = row["id"].as_str().unwrap().to_owned();
    let cleared = json!({ "name": "Roof", "description": "", "archived": "" });
    browser
        .submit("PUT", &format!("/app/projects/{id}"), cleared)
        .await;
    let (status, _, page) = browser
        .visit("GET", &format!("/app/projects/{id}/edit"), None)
        .await;
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["props"]["row"]["archived"], Value::Null, "{page}");
    assert_eq!(page["props"]["row"]["description"], "", "{page}");
    assert_eq!(page["props"]["row"]["name"], "Roof", "{page}");
}
