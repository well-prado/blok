//! End-to-end tests for `blok-cli` (`blokctl`) covering the complete developer journey from an empty folder.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines
)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Command;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use blok_cli::commands::dev::{build_project_dev_server, build_project_prod_server};
use blok_cli::{Cli, execute_cli};
use blok_domain::{HostOs, JsonSchema, NodeContract};
use blok_engine::{FakeBinaryProbe, HostBinaryProbe};
use blok_http::sign_jwt_hs256;
use blok_proto::descriptor_from_contract;
use blok_proto::v1::node_runtime_server::{NodeRuntime, NodeRuntimeServer};
use blok_proto::v1::{
    ExecuteEvent, ExecuteRequest, ExecuteResponse, HealthRequest, HealthResponse, ListNodesRequest,
    ListNodesResponse, health_response,
};
use clap::Parser;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::transport::Server as TonicServer;
use tonic::{Request as TonicRequest, Response as TonicResponse, Status as TonicStatus};
use tower::ServiceExt;

fn fresh_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("blok-cli-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn post_login(app: &axum::Router, creds: &str) -> (StatusCode, Value) {
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/auth/login")
                .header("content-type", "application/json")
                .body(Body::from(creds.to_owned()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 64 * 1024)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn run_args(
    dir: &Path,
    args: &[&str],
    probe: &FakeBinaryProbe,
) -> Result<String, blok_domain::BlokError> {
    let mut full = vec!["blokctl"];
    full.extend_from_slice(args);
    let cli = Cli::parse_from(full);
    // Boxed: the futures of a long test, kept in its own, leave clap no room on a 2 MiB stack.
    Box::pin(execute_cli(cli, dir, probe)).await
}

#[tokio::test]
async fn full_developer_journey_init_runtimes_marketplace_wasi_run_and_openapi() {
    let dir = fresh_dir("journey");
    let probe = FakeBinaryProbe::new(HostOs::MacOs)
        .with_binary("node", "v22.14.0")
        .with_binary("python3", "Python 3.12.5");

    // 1. Initialize project with WASI runtime
    let init_out = run_args(
        &dir,
        &["init", "acme-shop", "--runtimes", "runtime.wasi"],
        &probe,
    )
    .await
    .unwrap();
    assert!(init_out.contains("Initialized Blok project \"acme-shop\""));
    let reinit_err = run_args(&dir, &["init", "acme-shop"], &probe)
        .await
        .unwrap_err();
    assert_eq!(reinit_err.code, "project_already_initialized");
    let path_err = run_args(&dir, &["init", "../escape"], &probe)
        .await
        .unwrap_err();
    assert_eq!(path_err.code, "invalid_project_name");
    let force_out = run_args(
        &dir,
        &["init", "acme-shop", "--runtimes", "runtime.wasi", "--force"],
        &probe,
    )
    .await
    .unwrap();
    assert!(force_out.contains("Initialized Blok project \"acme-shop\""));
    // `init <name>` creates the project folder; nothing lands in the directory it ran from.
    assert!(!dir.join("blok.json").exists());
    let dir = dir.join("acme-shop");
    assert!(dir.join("blok.json").exists());
    assert!(dir.join("AGENTS.md").exists());
    assert!(dir.join("CLAUDE.md").exists());
    assert!(dir.join(".blok/project-workflow.schema.json").exists());

    // 2. `runtime list` displays READY for node/python3/wasi and MISSING with install command for ruby
    let list_out = run_args(&dir, &["runtime", "list"], &probe).await.unwrap();
    assert!(list_out.contains("[READY]   runtime.nodejs"));
    assert!(list_out.contains("[MISSING] runtime.ruby"));
    assert!(list_out.contains("brew install ruby"));

    // 3. `runtime add runtime.ruby` fails closed asking developer to install Ruby first!
    let add_err = run_args(&dir, &["runtime", "add", "runtime.ruby"], &probe)
        .await
        .unwrap_err();
    assert_eq!(add_err.code, "missing_host_runtime");
    assert!(add_err.message.contains("brew install ruby"));

    // 4. Adding with `--allow-missing` causes `doctor` and `run` to refuse until installed!
    run_args(
        &dir,
        &["runtime", "add", "runtime.ruby", "--allow-missing"],
        &probe,
    )
    .await
    .unwrap();
    let doc_err = run_args(&dir, &["doctor"], &probe).await.unwrap_err();
    assert_eq!(doc_err.code, "doctor_failed");
    assert!(doc_err.message.contains("brew install ruby"));

    run_args(&dir, &["runtime", "remove", "runtime.ruby"], &probe)
        .await
        .unwrap();
    run_args(&dir, &["runtime", "add", "runtime.python3"], &probe)
        .await
        .unwrap();

    // 5. Layer 2 Marketplace: list all 8 official modular blocks + eject `@blok/auth`, `@blok/storage`, `@blok/teams`
    let blocks_out = run_args(&dir, &["blocks", "list"], &probe).await.unwrap();
    for expected in [
        "@blok/auth",
        "@blok/billing",
        "@blok/notifications",
        "@blok/storage",
        "@blok/queue",
        "@blok/mail",
        "@blok/webhooks",
        "@blok/teams",
    ] {
        assert!(
            blocks_out.contains(expected),
            "missing block {expected} in:\n{blocks_out}"
        );
    }

    let add_auth = run_args(&dir, &["add", "block", "@blok/auth", "--db", "sql"], &probe)
        .await
        .unwrap();
    assert!(add_auth.contains("Ejected @blok/auth"));
    run_args(
        &dir,
        &["add", "block", "@blok/storage", "--db", "s3"],
        &probe,
    )
    .await
    .unwrap();
    run_args(
        &dir,
        &["add", "block", "@blok/teams", "--db", "sql"],
        &probe,
    )
    .await
    .unwrap();
    let check_out = run_args(&dir, &["check"], &probe).await.unwrap();
    assert!(check_out.contains("Check OK: 7 workflow(s)"));

    // 6. Layer 1 Marketplace: install `@blok/stripe` WASI 0.2 component with provenance + execute LIVE!
    let install_out = run_args(
        &dir,
        &["install", "@blok/stripe", "--require-provenance"],
        &probe,
    )
    .await
    .unwrap();
    assert!(install_out.contains("Installed @blok/stripe@1.0.0"));

    let run_out = run_args(
        &dir,
        &["run", "stripe/charge@1", "--input", r#"{"amount":2500}"#],
        &probe,
    )
    .await
    .unwrap();
    let charge: Value = serde_json::from_str(&run_out).unwrap();
    assert_eq!(charge["chargeId"], "ch_wasi_001");
    assert_eq!(charge["status"], "succeeded");

    // 7. Managed connections S10 never print secret values
    run_args(
        &dir,
        &[
            "connection",
            "add",
            "stripe",
            "--name",
            "prod-stripe",
            "--field",
            "apiKey=sk_live_super_secret",
        ],
        &probe,
    )
    .await
    .unwrap();
    let conn_list = run_args(&dir, &["connection", "list"], &probe)
        .await
        .unwrap();
    assert!(conn_list.contains("prod-stripe"));
    assert!(!conn_list.contains("sk_live_super_secret"));

    // 8. Doctor passes completely
    let doc_ok = run_args(&dir, &["doctor"], &probe).await.unwrap();
    assert!(doc_ok.contains("Doctor OK"));

    // 9. OpenAPI 3.1 includes starter + ejected @blok/auth routes with bearerAuth
    let spec_raw = run_args(&dir, &["openapi"], &probe).await.unwrap();
    let spec: Value = serde_json::from_str(&spec_raw).unwrap();
    assert_eq!(spec["openapi"], "3.1.0");
    assert!(spec["paths"]["/hello"]["post"].is_object());
    assert!(spec["paths"]["/auth/me"]["get"]["responses"]["401"].is_object());

    // 11. `blokctl new node` (Python 3) + `blokctl new workflow` -> executes LIVE via persistent worker!
    run_args(
        &dir,
        &["new", "node", "calc/echo@1", "--runtime", "python3"],
        &probe,
    )
    .await
    .unwrap();
    assert!(dir.join("nodes/v1/echo/echo.py").is_file());
    run_args(
        &dir,
        &["new", "workflow", "CalcEcho", "--node", "calc/echo@1"],
        &probe,
    )
    .await
    .unwrap();
    // The new workflow is wired by the node's contract, and never written over.
    let again = run_args(&dir, &["new", "workflow", "CalcEcho"], &probe)
        .await
        .unwrap_err();
    assert_eq!(again.code, "workflow_already_exists");
    let ignored = std::fs::read_to_string(dir.join(".gitignore")).unwrap();
    for line in [".env", "node_modules/", ".blok/mail-outbox/"] {
        assert!(ignored.lines().any(|l| l == line), "{line}: {ignored}");
    }
    let unknown = run_args(&dir, &["run", "echo"], &probe).await.unwrap_err();
    assert!(
        format!("{unknown:?}").contains("blokctl run calc/echo@1"),
        "{unknown:?}"
    );
    let py_run = run_args(
        &dir,
        &["run", "calc/echo@1", "--input", r#"{"v":42}"#],
        &probe,
    )
    .await
    .unwrap();
    let py_json: Value = serde_json::from_str(&py_run).unwrap();
    assert_eq!(py_json["ok"], true);
    assert_eq!(py_json["echo"]["v"], 42);

    // 12. `blokctl dev` server executes starter + ejected modular blocks LIVE (Node.js + Python 3 + WASI)!
    let dev_probe = Arc::new(
        FakeBinaryProbe::new(HostOs::MacOs)
            .with_binary("node", "v22.14.0")
            .with_binary("python3", "Python 3.12.5"),
    ) as Arc<dyn HostBinaryProbe>;
    let dev_server = build_project_dev_server(&dir, None, Arc::clone(&dev_probe))
        .await
        .unwrap();
    let dev_app = dev_server.into_router();
    let dev_creds = r#"{"email":"dev@blok.dev","password":"secret123"}"#;

    // Sign-up is off by default: an unknown email is refused, never auto-registered.
    let (refused, _) = post_login(&dev_app, dev_creds).await;
    assert_eq!(refused, StatusCode::UNAUTHORIZED);

    // Enabling it is an explicit edit of the ejected login workflow.
    let login_wf = dir.join("workflows/v1/auth/login/login.json");
    let login_src = std::fs::read_to_string(&login_wf).unwrap();
    assert!(login_src.contains(r#""allowSignup": false"#));
    std::fs::write(
        &login_wf,
        login_src.replace(r#""allowSignup": false"#, r#""allowSignup": true"#),
    )
    .unwrap();
    let dev_app = build_project_dev_server(&dir, None, dev_probe)
        .await
        .unwrap()
        .into_router();

    let hello_res = dev_app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/hello")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"name":"Wellington"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(hello_res.status(), StatusCode::OK);
    let hello_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(hello_res.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(hello_json["greeting"], "Hello, Wellington!");

    let (login_status, login_json) = post_login(&dev_app, dev_creds).await;
    assert_eq!(login_status, StatusCode::OK);
    let token = login_json["token"].as_str().unwrap();
    // No `jwt` connection bound yet: only `blokctl dev` accepts this token.
    assert!(
        token.starts_with("dev:usr_"),
        "unexpected dev token {token}"
    );

    let me_res = dev_app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/auth/me")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(me_res.status(), StatusCode::OK);
    let me_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(me_res.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(me_json["adapter"], "sql");

    let team_res = dev_app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/teams")
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::from(r#"{"name":"Core Team"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(team_res.status(), StatusCode::CREATED);

    let st_health = dev_app
        .clone()
        .oneshot(Request::get("/__blok/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(st_health.status(), StatusCode::OK);
    let st_health_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(st_health.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(st_health_json["engine"], "rust");
    assert_eq!(st_health_json["workflows"], 8);

    let openapi_res = dev_app
        .oneshot(Request::get("/openapi.json").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(openapi_res.status(), StatusCode::OK);

    // 13. Production `blokctl serve`: fail-closed without JWT secret, rejects `dev:` token, accepts valid HS256 JWT!
    let prod_probe = Arc::new(
        FakeBinaryProbe::new(HostOs::MacOs)
            .with_binary("node", "v22.14.0")
            .with_binary("python3", "Python 3.12.5"),
    ) as Arc<dyn HostBinaryProbe>;
    let missing_auth = build_project_prod_server(&dir, None, false, None, Arc::clone(&prod_probe))
        .await
        .unwrap_err();
    assert_eq!(missing_auth.code, "missing_authenticator");

    // No `jwt` connection is configured: `serve` binds the secret it verifies tokens with, so the
    // ejected login signs tokens this server accepts instead of `dev:` ones every route refuses.
    let prod_app = build_project_prod_server(
        &dir,
        Some("prod-super-secret"),
        false,
        None,
        Arc::clone(&prod_probe),
    )
    .await
    .unwrap()
    .into_router();

    // Studio disabled by default in production `serve`
    let prod_studio = prod_app
        .clone()
        .oneshot(Request::get("/__blok/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(prod_studio.status(), StatusCode::NOT_FOUND);

    // Dev bearer token MUST be rejected in production (401)
    let dev_tok_rejected = prod_app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/auth/me")
                .header("authorization", "Bearer dev:hacker")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(dev_tok_rejected.status(), StatusCode::UNAUTHORIZED);

    // Valid HS256 JWT passes production auth and executes `/auth/me`, which finds no such user:
    // 401 `unknown_user` from the handler, not the trigger's missing/invalid token.
    let valid_jwt = sign_jwt_hs256(
        b"prod-super-secret",
        &json!({ "sub": "usr_prod_42", "roles": ["admin"], "exp": 4_102_444_800_u64 }),
    );
    let prod_me = prod_app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/auth/me")
                .header("authorization", format!("Bearer {valid_jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(prod_me.status(), StatusCode::UNAUTHORIZED);
    let prod_me_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(prod_me.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(prod_me_json["error"], "unknown_user", "{prod_me_json}");

    // The ejected login receives the server's `jwt` connection and issues a real HS256 JWT.
    let (prod_login_status, prod_login) = post_login(&prod_app, dev_creds).await;
    assert_eq!(prod_login_status, StatusCode::OK);
    let issued = prod_login["token"].as_str().unwrap();
    assert!(!issued.starts_with("dev:"), "login still issues dev tokens");
    assert_eq!(issued.split('.').count(), 3);
    let me_with_issued = prod_app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/auth/me")
                .header("authorization", format!("Bearer {issued}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(me_with_issued.status(), StatusCode::OK);

    // Production Studio (`serve --studio`) MUST require valid Bearer JWT (401 without, 200 with JWT)
    let prod_studio_app =
        build_project_prod_server(&dir, Some("prod-super-secret"), true, None, prod_probe)
            .await
            .unwrap()
            .into_router();
    let studio_unauth = prod_studio_app
        .clone()
        .oneshot(Request::get("/__blok/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(studio_unauth.status(), StatusCode::UNAUTHORIZED);
    // An app user, even with the app's `admin` role, is not a Studio operator.
    let studio_jwt = sign_jwt_hs256(
        b"prod-super-secret",
        &json!({ "sub": "ops", "scope": "blok:studio", "exp": 4_102_444_800_u64 }),
    );
    for (token, expected) in [
        (&valid_jwt, StatusCode::FORBIDDEN),
        (&studio_jwt, StatusCode::OK),
    ] {
        let studio = prod_studio_app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/__blok/health")
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(studio.status(), expected);
    }

    // 14. `blokctl deploy init` generates runtime-aware Dockerfile + KEDA, Cloud Run, Fly.io, AWS Lambda and Azure manifests!
    for target in ["keda", "cloudrun", "fly", "aws-lambda", "azure"] {
        let out = run_args(&dir, &["deploy", "init", "--target", target], &probe)
            .await
            .unwrap();
        assert!(out.contains(&format!("target: {target}")));
    }
    let dockerfile = std::fs::read_to_string(dir.join("Dockerfile")).unwrap();
    assert!(dockerfile.contains("python3"));
    assert!(dockerfile.contains("COPY . .") || dockerfile.contains("COPY --chown=blok:blok . ."));
    assert!(dockerfile.contains("blokctl\", \"serve\""));
    let dockerignore = std::fs::read_to_string(dir.join(".dockerignore")).unwrap();
    assert!(dockerignore.contains(".blok/*.secret.json"));
    assert!(dockerignore.contains(".blok/*.sqlite*"));
    let keda_http =
        std::fs::read_to_string(dir.join("deploy/keda/http-scaled-object.yaml")).unwrap();
    assert!(keda_http.contains("kind: InterceptorRoute"));
    let scaler = std::fs::read_to_string(dir.join("deploy/keda/queue-scaled-object.yaml")).unwrap();
    assert!(scaler.contains("minReplicaCount: 0"));
    assert!(scaler.contains("type: external-push") && scaler.contains("type: postgresql"));
    let cloudrun = std::fs::read_to_string(dir.join("deploy/cloudrun/service.yaml")).unwrap();
    assert!(
        cloudrun.contains("            periodSeconds: 1"),
        "Cloud Run probes every 10 s by default, which adds 8 s to a cold start: {cloudrun}"
    );
    let fly = std::fs::read_to_string(dir.join("fly.toml")).unwrap();
    assert!(fly.contains("auto_stop_machines = \"stop\""));
    assert!(fly.contains("kill_timeout = \"30s\""));
    assert!(dir.join("Dockerfile.lambda").is_file());
    let sam = std::fs::read_to_string(dir.join("deploy/aws-lambda/template.yaml")).unwrap();
    assert!(sam.contains("NoEcho: true"));
    assert!(sam.contains("!Ref BlokJwtSecret"));
    assert!(
        sam.contains("DATABASE_URL: !Ref DatabaseUrl"),
        "a function has no disk for SQLite"
    );
    assert!(!sam.contains("change-me-in-secrets-manager"));
    let azure: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join("deploy/azure/containerapp.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        azure["properties"]["configuration"]["ingress"]["targetPort"],
        8080
    );
    assert_eq!(
        azure["properties"]["template"]["containers"][0]["probes"][0]["httpGet"]["path"],
        "/ready"
    );
    let azure_readme = std::fs::read_to_string(dir.join("deploy/azure/README.md")).unwrap();
    assert!(azure_readme.contains("az rest --method put"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn compiled_blokctl_binary_runs_e2e_from_empty_directory() {
    let dir = fresh_dir("bin");
    let bin = env!("CARGO_BIN_EXE_blokctl");

    let status = Command::new(bin)
        .args(["--cwd", dir.to_str().unwrap(), "init", "."])
        .output()
        .unwrap();
    assert!(
        status.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&status.stderr)
    );

    let list = Command::new(bin)
        .args(["runtime", "list"])
        .output()
        .unwrap();
    assert!(list.status.success());
    let stdout = String::from_utf8_lossy(&list.stdout);
    assert!(stdout.contains("[READY]   runtime.wasi"));

    let blocks = Command::new(bin).args(["blocks", "list"]).output().unwrap();
    assert!(blocks.status.success());
    assert!(String::from_utf8_lossy(&blocks.stdout).contains("@blok/teams"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn production_s10_env_secrets_and_background_queue_workers_work_end_to_end() {
    use blok_cli::commands::dev::spawn_background_workers;
    use blok_cli::commands::workflow::{merge_connections_from_env, merge_connections_from_json};
    use blok_domain::{
        Entry, JsonSchema, NodeContract, OrderedInputs, QueueTrigger, Step, Trigger, Workflow,
    };
    use blok_engine::{
        DispatchItem, DispatchStatus, DispatchStore, EngineBuilder, MemorySecretStore, RunJournal,
        SecretStore,
    };
    use blok_store_memory::MemoryStore;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicU32, Ordering};

    struct CountNode {
        contract: NodeContract,
        hits: Arc<AtomicU32>,
    }
    #[async_trait::async_trait]
    impl blok_engine::NodeHandler for CountNode {
        fn contract(&self) -> &NodeContract {
            &self.contract
        }
        async fn run(
            &self,
            _input: Value,
            _ctx: &blok_engine::NodeContext,
        ) -> Result<Value, blok_domain::BlokError> {
            self.hits.fetch_add(1, Ordering::SeqCst);
            Ok(json!({ "done": true }))
        }
    }

    // 1. S10 production secrets via BLOK_CONNECTIONS_JSON + BLOK_CONN_<ALIAS>__<FIELD>
    let mut store = MemorySecretStore::new();
    let n1 = merge_connections_from_json(
        &mut store,
        r#"{"prod-stripe":{"apiKey":"sk_live_from_json"}}"#,
    )
    .unwrap();
    assert_eq!(n1, 1);
    // A number and a boolean are kept as text, a list is refused by name (BLOK-306).
    let mut mixed = MemorySecretStore::new();
    let given = r#"{"cloud":{"port":587,"customer_domains":true,"unset":null}}"#;
    merge_connections_from_json(&mut mixed, given).unwrap();
    let cloud = mixed.resolve_connection("cloud").unwrap();
    assert_eq!(cloud.get("port").map(String::as_str), Some("587"));
    let domains = cloud.get("customer_domains").map(String::as_str);
    assert_eq!((domains, cloud.len()), (Some("true"), 2));
    for (given, names) in [
        (
            r#"{"cloud":{"hosts":["hidden"]}}"#,
            r#"field "hosts" of connection "cloud""#,
        ),
        (r#"{"db":"hidden"}"#, r#"connection "db""#),
    ] {
        let err = merge_connections_from_json(&mut mixed, given).unwrap_err();
        assert!(err.message.contains(names), "{}", err.message);
        assert!(!err.message.contains("hidden"), "{}", err.message);
    }
    let n2 = merge_connections_from_env(
        &mut store,
        vec![(
            "BLOK_CONN_resend__apiKey".to_owned(),
            "re_live_from_env".to_owned(),
        )],
    );
    assert_eq!(n2, 1);
    let stripe = store.resolve_connection("prod-stripe").unwrap();
    assert_eq!(
        stripe.get("apiKey").map(String::as_str),
        Some("sk_live_from_json")
    );
    let resend = store.resolve_connection("resend").unwrap();
    assert_eq!(
        resend.get("apiKey").map(String::as_str),
        Some("re_live_from_env")
    );

    // 2. Background worker poller drains DispatchStore queue jobs and exits cleanly on shutdown

    let hits = Arc::new(AtomicU32::new(0));
    let mut out = BTreeMap::new();
    out.insert("done".to_owned(), JsonSchema::kind("boolean"));
    let contract = NodeContract::new(
        "jobs/count@1",
        JsonSchema::object(BTreeMap::new(), vec![]),
        JsonSchema::object(out, vec!["done".to_owned()]).closed(),
    );
    let wf = Workflow {
        input: None,
        schema: None,
        name: "CountJob".to_owned(),
        description: None,
        version: Some("1.0.0".to_owned()),
        trigger: Some(Trigger {
            queue: Some(QueueTrigger {
                name: "emails".to_owned(),
                concurrency: None,
                max_attempts: None,
                dead_letter: false,
                fair: false,
            }),
            ..Trigger::default()
        }),
        steps: vec![Entry::Step(Step {
            name: "run".to_owned(),
            node: "jobs/count@1".to_owned(),
            inputs: OrderedInputs::new(),
            connect: BTreeMap::new(),
            sealed: BTreeMap::new(),
            stream: None,
            condition: None,
            each: None,
            concurrency: None,
            until: None,
            retries: None,
            deadline: None,
            off: false,
            never_store: false,
            on_error: None,
            catch: None,
            undo: None,
            output: None,
        })],
        result: None,
        response: None,
        tags: std::collections::BTreeMap::new(),
        timeout: None,
        never_store: false,
        continuous: false,
    };
    let mem = Arc::new(MemoryStore::new());
    let (engine, _) = EngineBuilder::new()
        .node(Arc::new(CountNode {
            contract,
            hits: Arc::clone(&hits),
        }))
        .workflow("workflows/count-job@1", wf.clone())
        .journal(Arc::clone(&mem) as Arc<dyn blok_engine::RunJournal>)
        .build()
        .unwrap();
    let engine = Arc::new(engine);

    mem.enqueue(&DispatchItem {
        id: "job_1".to_owned(),
        queue: "emails".to_owned(),
        payload: json!({ "to": "a@b.com" }),
        status: DispatchStatus::Pending,
        claimed_by: None,
        lease_until_ms: None,
        attempts: 0,
        created_at_ms: 0,
        ..DispatchItem::default()
    })
    .await
    .unwrap();
    // 3. A run whose process died (its lease long expired) is claimed and finished (ADR 0022).
    mem.start_run(&blok_engine::RunRecord {
        run_id: "run_orphan".to_owned(),
        workflow_id: "workflows/count-job@1".to_owned(),
        plan_hash: None,
        status: blok_engine::RunStatus::Running,
        input: json!({}),
        auth: None,
        output: None,
        error: None,
        wakeup_step_key: None,
        wakeup_at_ms: None,
        run_key: None,
        parent_run_id: None,
        abandoned: None,
        retry_of: None,
        cancel: None,
        waited_ms: 0,
        created_at_ms: 1,
        updated_at_ms: 1,
        lease: blok_engine::RunLease {
            owner: Some("dead-process".to_owned()),
            generation: 1,
            attempt: 1,
            lease_until_ms: Some(2),
            next_at_ms: Some(2),
        },
        facts: blok_engine::RunFacts::default(),
    })
    .await
    .unwrap();
    let (tx, rx) = tokio::sync::watch::channel(false);
    let dispatch = Arc::clone(&mem) as Arc<dyn DispatchStore>;
    let leases = Arc::clone(&mem) as Arc<dyn blok_engine::ConcurrencyLeaseStore>;
    let marks = Arc::clone(&mem) as Arc<dyn blok_engine::StudioMetadataStore>;
    let handle = spawn_background_workers(
        engine,
        &dispatch,
        &leases,
        &marks,
        &[("workflows/count-job@1".to_owned(), wf)],
        (50, 32),
        rx,
    );
    for _ in 0..20 {
        if hits.load(Ordering::SeqCst) == 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    let orphan = mem.get_run("run_orphan").await.unwrap().unwrap();
    assert_eq!(orphan.status, blok_engine::RunStatus::Completed);
    let _ = tx.send(true);
    handle.await.unwrap();
}

#[tokio::test]
async fn modular_observability_is_opt_in_and_exposes_prometheus_metrics_when_added() {
    let dir = fresh_dir("obs");
    let probe = FakeBinaryProbe::new(HostOs::MacOs).with_binary("node", "v22.14.0");
    run_args(
        &dir,
        &[
            "init",
            "obs-app",
            "--runtimes",
            "runtime.wasi,runtime.nodejs",
        ],
        &probe,
    )
    .await
    .unwrap();
    let dir = dir.join("obs-app");

    // 1. Minimal by default: `/metrics` MUST return 404 until opted in!
    let dev_probe = Arc::new(FakeBinaryProbe::new(HostOs::MacOs).with_binary("node", "v22.14.0"))
        as Arc<dyn HostBinaryProbe>;
    let minimal_app = build_project_dev_server(&dir, None, Arc::clone(&dev_probe))
        .await
        .unwrap()
        .into_router();
    let before = minimal_app
        .oneshot(Request::get("/metrics").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(before.status(), StatusCode::NOT_FOUND);

    // 2. `blokctl obs list` & `blokctl obs status` reflect minimal state
    let list = run_args(&dir, &["obs", "list"], &probe).await.unwrap();
    assert!(list.contains("[available] metrics"));
    assert!(list.contains("[available] stack"));
    let st_min = run_args(&dir, &["obs", "status"], &probe).await.unwrap();
    assert!(st_min.contains("minimal"));

    // 3. `blokctl obs add stack --tier full` auto-installs metrics, dashboards, alerting, logging, tracing
    let added = run_args(&dir, &["obs", "add", "stack", "--tier", "full"], &probe)
        .await
        .unwrap();
    assert!(added.contains("observability/docker-compose.yml"));
    assert!(dir.join("observability/prometheus.yml").is_file());
    assert!(dir.join("observability/tempo.yaml").is_file());
    assert!(dir.join("observability/alerts/blok-alerts.yml").is_file());
    assert!(
        dir.join("observability/grafana/dashboards/blok-overview.json")
            .is_file()
    );

    // 4. Now `/metrics` is LIVE and records Prometheus counters + histograms on workflow execution!
    let obs_app = build_project_dev_server(&dir, None, dev_probe)
        .await
        .unwrap()
        .into_router();
    let hello = obs_app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/hello")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"name":"Grafana"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(hello.status(), StatusCode::OK);

    let metrics_res = obs_app
        .oneshot(Request::get("/metrics").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(metrics_res.status(), StatusCode::OK);
    let body = String::from_utf8(
        axum::body::to_bytes(metrics_res.into_body(), 128 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(body.contains("blok_workflow_runs_total{service=\"obs-app\",workflow=\"workflows/hello@1\",status=\"ok\"} 1"));
    assert!(body.contains("blok_workflow_duration_ms_bucket"));
    assert!(body.contains(
        "blok_node_calls_total{service=\"obs-app\",node=\"demo/greet@1\",status=\"ok\"} 1"
    ));

    // 5. Removing `stack` cleans up stack files cleanly
    run_args(&dir, &["obs", "remove", "stack"], &probe)
        .await
        .unwrap();
    assert!(!dir.join("observability/docker-compose.yml").exists());

    let _ = std::fs::remove_dir_all(&dir);
}

struct MockGoSidecar {
    contract: NodeContract,
}

#[tonic::async_trait]
impl NodeRuntime for MockGoSidecar {
    type ExecuteStreamStream = Pin<
        Box<dyn tokio_stream::Stream<Item = Result<ExecuteEvent, TonicStatus>> + Send + 'static>,
    >;

    async fn execute(
        &self,
        request: TonicRequest<ExecuteRequest>,
    ) -> Result<TonicResponse<ExecuteResponse>, TonicStatus> {
        let req = request.into_inner();
        let input: Value = serde_json::from_slice(&req.inputs)
            .map_err(|e| TonicStatus::invalid_argument(e.to_string()))?;
        let a = input["a"].as_i64().unwrap_or(0);
        let b = input["b"].as_i64().unwrap_or(0);
        let out = json!({ "sum": a + b, "runtime": "runtime.go" });
        Ok(TonicResponse::new(ExecuteResponse {
            success: true,
            data: serde_json::to_vec(&out).unwrap(),
            content_type: "application/json".to_owned(),
            error: None,
            vars_delta: Vec::new(),
            logs: Vec::new(),
            metrics: None,
        }))
    }

    async fn execute_stream(
        &self,
        _request: TonicRequest<ExecuteRequest>,
    ) -> Result<TonicResponse<Self::ExecuteStreamStream>, TonicStatus> {
        Ok(TonicResponse::new(Box::pin(tokio_stream::empty())))
    }

    async fn health(
        &self,
        _request: TonicRequest<HealthRequest>,
    ) -> Result<TonicResponse<HealthResponse>, TonicStatus> {
        Ok(TonicResponse::new(HealthResponse {
            status: i32::from(health_response::Status::Serving),
            sdk_version: "3.0.0-alpha.0".to_owned(),
            registered_nodes: vec![self.contract.id.clone()],
        }))
    }

    async fn list_nodes(
        &self,
        _request: TonicRequest<ListNodesRequest>,
    ) -> Result<TonicResponse<ListNodesResponse>, TonicStatus> {
        Ok(TonicResponse::new(ListNodesResponse {
            nodes: vec![descriptor_from_contract(&self.contract)],
            sdk_name: "blok-go".to_owned(),
            sdk_version: "3.0.0-alpha.0".to_owned(),
            proto_version: "1.0.0".to_owned(),
            capabilities: Vec::new(),
        }))
    }
}

/// A probe reporting every built-in toolchain as installed at a supported version.
fn every_toolchain_probe() -> FakeBinaryProbe {
    FakeBinaryProbe::new(HostOs::MacOs)
        .with_binary("node", "v22.14.0")
        .with_binary("go", "go version go1.23.4 darwin/arm64")
        .with_binary("bun", "1.1.38")
        .with_binary("python3", "Python 3.12.4")
        .with_binary("rustc", "rustc 1.90.0")
        .with_binary("java", "openjdk version \"21.0.2\"")
        .with_binary("kotlinc", "info: kotlinc-jvm 2.1.0")
        .with_binary("dotnet", "9.0.100")
        .with_binary("php", "PHP 8.3.4 (cli)")
        .with_binary("ruby", "ruby 3.3.0")
        .with_binary("elixir", "Elixir 1.18.1 (compiled with Erlang/OTP 27)")
        .with_binary("swift", "Swift version 6.0.3")
        .with_binary("dart", "Dart SDK version: 3.5.0")
}

#[tokio::test]
async fn all_13_language_scaffolds_and_live_grpc_sidecar_runtime_execution() {
    let dir = fresh_dir("all-runtimes");
    let probe = every_toolchain_probe();

    run_args(&dir, &["init", ".", "--runtimes", "runtime.nodejs"], &probe)
        .await
        .unwrap();

    // 1. Verify `blokctl new node` scaffolds all 13 authoring languages, each on a persistent local
    //    worker (compiled languages build into .blok/build/ on first use)
    let langs = [
        ("nodejs", "mjs", false),
        ("bun", "ts", false),
        ("python3", "py", false),
        ("go", "go", true),
        ("rust", "rs", true),
        ("java", "java", true),
        ("kotlin", "kt", true),
        ("csharp", "cs", true),
        ("php", "php", false),
        ("ruby", "rb", false),
        ("elixir", "ex", false),
        ("swift", "swift", true),
        ("dart", "dart", true),
    ];
    for (lang, ext, compiled) in langs {
        let id = format!("poly/echo-{lang}@1");
        let out = run_args(&dir, &["new", "node", &id, "--runtime", lang], &probe)
            .await
            .unwrap();
        assert!(
            dir.join(format!("nodes/v1/echo-{lang}/echo-{lang}.contract.json"))
                .is_file()
        );
        assert!(
            dir.join(format!("nodes/v1/echo-{lang}/echo-{lang}.{ext}"))
                .is_file(),
            "missing handler for {lang} (.{ext})"
        );
        assert!(
            out.contains("Runs on the persistent runtime."),
            "expected local worker hint for {lang}, got: {out}"
        );
        assert_eq!(
            out.contains("in blok.json"),
            lang != "nodejs",
            "runtime registration for {lang}: {out}"
        );
        assert_eq!(
            out.contains("Compiled into .blok/build/"),
            compiled,
            "compiled hint for {lang}: {out}"
        );
    }

    // 2. Boot a REAL loopback gRPC sidecar serving `go/calc@1`
    let calc_contract = NodeContract::new(
        "go/calc@1",
        JsonSchema::object(
            BTreeMap::from([
                ("a".to_owned(), JsonSchema::kind("integer")),
                ("b".to_owned(), JsonSchema::kind("integer")),
            ]),
            vec!["a".to_owned(), "b".to_owned()],
        ),
        JsonSchema::object(
            BTreeMap::from([
                ("sum".to_owned(), JsonSchema::kind("integer")),
                ("runtime".to_owned(), JsonSchema::kind("string")),
            ]),
            vec!["sum".to_owned(), "runtime".to_owned()],
        ),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let endpoint = format!("http://{addr}");
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let server_handle = tokio::spawn(async move {
        let _ = TonicServer::builder()
            .add_service(NodeRuntimeServer::new(MockGoSidecar {
                contract: calc_contract,
            }))
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                let _ = shutdown_rx.await;
            })
            .await;
    });

    // 3. Register Go gRPC sidecar runtime with `--endpoint`
    let added = run_args(
        &dir,
        &["runtime", "add", "go", "--endpoint", &endpoint],
        &probe,
    )
    .await
    .unwrap();
    assert!(added.contains("runtime.go"));

    // 4. Execute `go/calc@1` LIVE via `blokctl run`
    let run_out = run_args(
        &dir,
        &["run", "go/calc@1", "--input", r#"{"a":19,"b":23}"#],
        &probe,
    )
    .await
    .unwrap();
    let run_json: Value = serde_json::from_str(&run_out).unwrap();
    assert_eq!(run_json["sum"], 42);
    assert_eq!(run_json["runtime"], "runtime.go");

    // 5. Wire an HTTP workflow calling `go/calc@1` and execute LIVE via `blokctl dev`!
    std::fs::write(
        dir.join("workflows/calc.json"),
        r#"{
  "$schema": "../.blok/project-workflow.schema.json",
  "name": "workflows/calc@1",
  "trigger": { "http": { "method": "POST", "path": "/calc", "status": 200 } },
  "steps": [
    {
      "name": "compute",
      "node": "go/calc@1",
      "inputs": { "a": "${request.body.a}", "b": "${request.body.b}" }
    }
  ]
}"#,
    )
    .unwrap();

    let dev_probe = Arc::new(every_toolchain_probe()) as Arc<dyn HostBinaryProbe>;
    let dev_app = build_project_dev_server(&dir, None, dev_probe)
        .await
        .unwrap()
        .into_router();
    let res = dev_app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/calc")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"a":100,"b":23}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body_bytes = axum::body::to_bytes(res.into_body(), 64 * 1024)
        .await
        .unwrap();
    let body_json: Value = serde_json::from_slice(&body_bytes).unwrap();
    assert_eq!(body_json["sum"], 123);
    assert_eq!(body_json["runtime"], "runtime.go");

    let _ = shutdown_tx.send(());
    let _ = server_handle.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn all_eight_official_layer2_blocks_execute_real_production_logic() {
    let dir = fresh_dir("all-8-blocks");
    let probe = FakeBinaryProbe::new(HostOs::MacOs).with_binary("bun", "1.4.5");
    run_args(&dir, &["init", ".", "--runtimes", "runtime.bun"], &probe)
        .await
        .unwrap();
    for (block, db) in [
        ("@blok/auth", "sql"),
        ("@blok/billing", "sql"),
        ("@blok/notifications", "sql"),
        ("@blok/storage", "s3"),
        ("@blok/queue", "sql"),
        ("@blok/mail", "resend"),
        ("@blok/webhooks", "sql"),
        ("@blok/teams", "sql"),
    ] {
        run_args(&dir, &["add", "block", block, "--db", db], &probe)
            .await
            .unwrap();
    }
    run_args(&dir, &["check"], &probe).await.unwrap();

    // Live webhook receiver for @blok/webhooks HMAC-SHA256 verification
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hook_port = listener.local_addr().unwrap().port();
    let got_sig = Arc::new(std::sync::Mutex::new(String::new()));
    let got_sig_srv = Arc::clone(&got_sig);
    let hook_task = tokio::spawn(async move {
        let app = axum::Router::new().route(
            "/hook",
            axum::routing::post(move |headers: axum::http::HeaderMap| {
                let sig = headers
                    .get("x-blok-signature")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                *got_sig_srv.lock().unwrap() = sig;
                async { axum::http::StatusCode::OK }
            }),
        );
        let _ = axum::serve(listener, app).await;
    });

    verify_auth_and_data_blocks(&dir, &probe).await;
    verify_io_blocks(&dir, &probe, hook_port, &got_sig).await;
    verify_teams_block_live(&dir).await;
    verify_queue_route_is_closed(&dir).await;
    hook_task.abort();

    // ADR 0020: block rows live in the project database, never in a per-container file.
    assert!(!dir.join(".blok/blocks.sqlite").exists());
    let users = sql_rows(
        &dev_sqlite(&dir),
        "SELECT email FROM blok_auth_users",
        vec![],
    )
    .await;
    assert_eq!(users.len(), 1);
    assert_eq!(users[0]["email"], "a@b.dev");
    let invoices = sql_rows(&dev_sqlite(&dir), "SELECT id FROM blok_invoices", vec![]).await;
    assert_eq!(invoices.len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

async fn verify_teams_block_live(dir: &std::path::Path) {
    let dev_probe = Arc::new(FakeBinaryProbe::new(HostOs::MacOs).with_binary("bun", "1.4.5"))
        as Arc<dyn HostBinaryProbe>;
    let app = build_project_dev_server(dir, None, dev_probe)
        .await
        .unwrap()
        .into_router();
    let res = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/teams")
                .header("authorization", "Bearer dev:usr_owner1")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"name":"Acme Core"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::CREATED);
    let body: Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 8192).await.unwrap())
            .unwrap();
    assert!(body["teamId"].as_str().unwrap().starts_with("team_"));
}

/// `POST /queues/:queue/jobs` pushes work the workers run with the app's connections: only an
/// admin enqueues, and a retried request with the same Idempotency-Key is the same job.
async fn verify_queue_route_is_closed(dir: &Path) {
    let probe = Arc::new(FakeBinaryProbe::new(HostOs::MacOs).with_binary("bun", "1.4.5"))
        as Arc<dyn HostBinaryProbe>;
    let app = build_project_prod_server(dir, Some("queue-secret-queue"), false, None, probe)
        .await
        .unwrap()
        .into_router();
    let bearer = |roles: Value| {
        let claims = json!({ "sub": "usr_q", "roles": roles, "exp": 4_102_444_800_u64 });
        format!("Bearer {}", sign_jwt_hs256(b"queue-secret-queue", &claims))
    };
    let (customer, admin) = (bearer(json!(["user"])), bearer(json!(["admin"])));
    let enqueue = |token: Option<&str>, key: Option<&str>| {
        let mut req =
            Request::post("/queues/emails/jobs").header("content-type", "application/json");
        if let Some(token) = token {
            req = req.header("authorization", token);
        }
        if let Some(key) = key {
            req = req.header("idempotency-key", key);
        }
        app.clone()
            .oneshot(req.body(Body::from(r#"{"to":"q@b.dev"}"#)).unwrap())
    };
    let status = |res: axum::response::Response| res.status();
    assert_eq!(
        status(enqueue(None, Some("k1")).await.unwrap()),
        StatusCode::UNAUTHORIZED
    );
    let as_customer = enqueue(Some(&customer), Some("k1")).await.unwrap();
    assert_eq!(status(as_customer), StatusCode::FORBIDDEN);
    let unkeyed = enqueue(Some(&admin), None).await.unwrap();
    assert_eq!(status(unkeyed), StatusCode::BAD_REQUEST);
    let mut jobs = Vec::new();
    for _ in 0..2 {
        let res = enqueue(Some(&admin), Some("k1")).await.unwrap();
        assert_eq!(res.status(), StatusCode::ACCEPTED);
        let body: Value =
            serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 8192).await.unwrap())
                .unwrap();
        jobs.push(body["jobId"].as_str().unwrap().to_owned());
    }
    assert_eq!(jobs[0], jobs[1], "a retried request is the same job");
}

async fn run_wf_json(dir: &Path, wf: &str, input: &str, probe: &FakeBinaryProbe) -> Value {
    let raw = run_args(dir, &["run", wf, "--input", input], probe)
        .await
        .unwrap();
    serde_json::from_str(&raw).unwrap()
}

async fn verify_auth_and_data_blocks(dir: &Path, probe: &FakeBinaryProbe) {
    let creds = r#"{"body":{"email":"a@b.dev","password":"pw-pw-pw-pw"}}"#;
    let refused = run_args(
        dir,
        &["run", "workflows/auth/login@1", "--input", creds],
        probe,
    )
    .await
    .unwrap_err();
    assert_eq!(refused.code, "invalid_credentials");
    let login_wf = dir.join("workflows/v1/auth/login/login.json");
    let login_src = std::fs::read_to_string(&login_wf).unwrap();
    std::fs::write(
        &login_wf,
        login_src.replace(r#""allowSignup": false"#, r#""allowSignup": true"#),
    )
    .unwrap();
    let login1 = run_wf_json(dir, "workflows/auth/login@1", creds, probe).await;
    let login2 = run_wf_json(dir, "workflows/auth/login@1", creds, probe).await;
    assert_eq!(login1["userId"], login2["userId"]);
    let bad = run_args(
        dir,
        &[
            "run",
            "workflows/auth/login@1",
            "--input",
            r#"{"body":{"email":"a@b.dev","password":"wrong-password"}}"#,
        ],
        probe,
    )
    .await
    .unwrap_err();
    assert_eq!(bad.code, "invalid_credentials");

    let inv = run_wf_json(
        dir,
        "workflows/billing/checkout@1",
        r#"{"body":{"amount":4999}}"#,
        probe,
    )
    .await;
    assert!(inv["invoiceId"].as_str().unwrap().starts_with("inv_"));
    let notif = run_wf_json(
        dir,
        "workflows/notifications/send@1",
        r#"{"body":{"recipient":"a@b.dev","message":"hi"}}"#,
        probe,
    )
    .await;
    assert_eq!(notif["delivered"], true);
}

/// An AWS Signature V4 PUT URL S3 accepts (BLOK-197), path-style on the region's endpoint.
fn assert_sigv4_put(url: &str) {
    assert!(
        url.starts_with("https://s3.sa-east-1.amazonaws.com/files/docs/a.pdf?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKTEST%2F"),
        "{url}"
    );
    assert!(url.contains("%2Fsa-east-1%2Fs3%2Faws4_request&"), "{url}");
    assert!(
        url.contains("&X-Amz-SignedHeaders=host&X-Amz-Signature="),
        "{url}"
    );
}

async fn verify_io_blocks(
    dir: &Path,
    probe: &FakeBinaryProbe,
    hook_port: u16,
    got_sig: &Arc<std::sync::Mutex<String>>,
) {
    // Signing blocks fail closed until their secret connection is bound.
    let unsigned = run_args(
        dir,
        &[
            "run",
            "workflows/storage/upload@1",
            "--input",
            r#"{"body":{"key":"docs/a.pdf"}}"#,
        ],
        probe,
    )
    .await
    .unwrap_err();
    assert_eq!(unsigned.code, "missing_connection");
    // The test receiver listens on loopback, which a webhook reaches only with allowPrivate.
    for fields in [
        &[
            "s3",
            "--name",
            "storage",
            "--field",
            "accessKeyId=AKTEST",
            "--field",
            "secretAccessKey=pw",
            "--field",
            "bucket=files",
            "--field",
            "region=sa-east-1",
        ][..],
        &[
            "webhooks",
            "--name",
            "webhooks",
            "--field",
            "secret=whsec_test_signing_secret",
            "--field",
            "allowPrivate=true",
        ][..],
    ] {
        let args: Vec<&str> = ["connection", "add"]
            .iter()
            .chain(fields)
            .copied()
            .collect();
        run_args(dir, &args, probe).await.unwrap();
    }

    let presign = run_wf_json(
        dir,
        "workflows/storage/upload@1",
        r#"{"body":{"key":"docs/a.pdf","contentType":"application/pdf"}}"#,
        probe,
    )
    .await;
    assert_sigv4_put(presign["uploadUrl"].as_str().unwrap());
    assert!(
        run_args(
            dir,
            &[
                "run",
                "workflows/storage/upload@1",
                "--input",
                r#"{"body":{"key":"../etc/passwd"}}"#,
            ],
            probe,
        )
        .await
        .is_err()
    );

    let job = run_wf_json(
        dir,
        "workflows/queue/enqueue@1",
        r#"{"params":{"queue":"emails"},"body":{"to":"a@b.dev"}}"#,
        probe,
    )
    .await;
    assert!(job["jobId"].as_str().unwrap().starts_with("job_"));
    assert!(dir.join(".blok/dev.sqlite").is_file());

    let mail = run_wf_json(
        dir,
        "workflows/mail/send@1",
        r#"{"body":{"to":"a@b.dev","template":"welcome","subject":"Hello"}}"#,
        probe,
    )
    .await;
    let msg_id = mail["messageId"].as_str().unwrap();
    assert!(
        dir.join(format!(".blok/mail-outbox/{msg_id}.eml"))
            .is_file()
    );

    let wh_in = format!(
        r#"{{"body":{{"url":"http://127.0.0.1:{hook_port}/hook","event":"order.paid","payload":{{"id":1}}}}}}"#
    );
    let wh = run_wf_json(dir, "workflows/webhooks/deliver@1", &wh_in, probe).await;
    assert_eq!(wh["status"], 200);
    let metadata = r#"{"body":{"url":"http://169.254.169.254/latest/meta-data","event":"x"}}"#;
    let refused = run_args(
        dir,
        &["run", "workflows/webhooks/deliver@1", "--input", metadata],
        probe,
    )
    .await
    .unwrap_err();
    assert_eq!(refused.code, "invalid_input", "{refused:?}");
    assert!(got_sig.lock().unwrap().starts_with("t="));
}

#[tokio::test]
async fn versioned_folder_layout_auto_groups_above_20_nodes_and_dedups_nested_workflows() {
    let dir = fresh_dir("v1-layout");
    let probe = FakeBinaryProbe::new(HostOs::MacOs).with_binary("bun", "1.4.5");
    run_args(&dir, &["init", ".", "--runtimes", "runtime.bun"], &probe)
        .await
        .unwrap();
    assert!(dir.join("nodes/v1/greet/greet.contract.json").is_file());
    assert!(dir.join("workflows/v1/hello/hello.json").is_file());

    // Add 19 more nodes (total reaches 20: still flat `nodes/v1/<name>/`)
    for i in 1..=19 {
        let id = format!("core/n{i}@1");
        run_args(&dir, &["new", "node", &id, "--runtime", "bun"], &probe)
            .await
            .unwrap();
        assert!(
            dir.join(format!("nodes/v1/n{i}/n{i}.contract.json"))
                .is_file()
        );
    }

    // 21st node (> 20 nodes): automatically grouped under `nodes/v1/<group>/<name>/`!
    run_args(
        &dir,
        &["new", "node", "issues/create@1", "--runtime", "bun"],
        &probe,
    )
    .await
    .unwrap();
    assert!(
        dir.join("nodes/v1/issues/create/create.contract.json")
            .is_file()
    );
    assert!(dir.join("nodes/v1/issues/create/create.ts").is_file());

    // Two grouped JSON workflows with the SAME leaf filename (`create.json`) must not collide!
    run_args(
        &dir,
        &[
            "new",
            "workflow",
            "issues/create",
            "--path",
            "/issues",
            "--node",
            "issues/create@1",
        ],
        &probe,
    )
    .await
    .unwrap();
    run_args(
        &dir,
        &[
            "new",
            "workflow",
            "cycles/create",
            "--path",
            "/cycles",
            "--node",
            "issues/create@1",
        ],
        &probe,
    )
    .await
    .unwrap();
    assert!(dir.join("workflows/v1/issues/create/create.json").is_file());
    assert!(dir.join("workflows/v1/cycles/create/create.json").is_file());

    let check_out = run_args(&dir, &["check"], &probe).await.unwrap();
    assert!(check_out.contains("Check OK: 3 workflow(s) validated against 21 contract(s)"));

    let res = run_wf_json(
        &dir,
        "workflows/cycles/create@1",
        r#"{"body":{"ok":true}}"#,
        &probe,
    )
    .await;
    assert_eq!(res["ok"], true);

    let _ = std::fs::remove_dir_all(&dir);
}

/// A deploy image ships polyglot workers prebuilt and no compiler: `serve` must not refuse to boot
/// over a missing `go`/`javac`/`kotlinc`, but must refuse a worker that cannot run, naming its
/// language. `dev` keeps checking the toolchains, which it needs to rebuild on edits.
#[tokio::test]
async fn serve_requires_runnable_polyglot_workers_not_their_compilers() {
    let dir = fresh_dir("serve-polyglot");
    std::fs::write(
        dir.join("blok.json"),
        r#"{"name":"poly","version":"0.1.0","runtimes":{"enabled":{"runtime.go":{},"runtime.java":{}}}}"#,
    )
    .unwrap();
    let node_dir = dir.join("nodes/v1/greet");
    std::fs::create_dir_all(&node_dir).unwrap();
    std::fs::write(
        node_dir.join("greet.contract.json"),
        r#"{"id":"demo/greet@1","input":{"type":"object"},"output":{"type":"object","additionalProperties":false}}"#,
    )
    .unwrap();
    // No class declaration: the Java worker rejects it before running `javac`, on any host.
    std::fs::write(node_dir.join("greet.java"), "interface Greet {}\n").unwrap();
    let nothing_installed =
        Arc::new(FakeBinaryProbe::new(HostOs::Linux)) as Arc<dyn HostBinaryProbe>;

    let serve_err =
        build_project_prod_server(&dir, None, false, None, Arc::clone(&nothing_installed))
            .await
            .unwrap_err();
    assert_eq!(serve_err.code, "invalid_handler", "{}", serve_err.message);
    assert!(
        serve_err
            .message
            .starts_with("runtime.java [invalid_handler]"),
        "{}",
        serve_err.message
    );
    let dev_err = build_project_dev_server(&dir, None, Arc::clone(&nothing_installed))
        .await
        .unwrap_err();
    assert_eq!(dev_err.code, "missing_host_runtime");

    let build_err = run_args(&dir, &["build"], &FakeBinaryProbe::new(HostOs::Linux))
        .await
        .unwrap_err();
    assert!(
        build_err.message.starts_with("runtime.java"),
        "{}",
        build_err.message
    );

    // Without polyglot handlers there is no worker to start: no compiler is needed to boot.
    std::fs::rename(node_dir.join("greet.java"), dir.join("greet.java.off")).unwrap();
    build_project_prod_server(&dir, None, false, None, nothing_installed)
        .await
        .unwrap();

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn init_starts_in_the_first_language_and_blocks_enable_the_runtime_they_need() {
    let dir = fresh_dir("go-first");
    let probe = every_toolchain_probe();
    run_args(
        &dir,
        &["init", ".", "--runtimes", "runtime.wasi,runtime.go"],
        &probe,
    )
    .await
    .unwrap();
    assert!(dir.join("nodes/v1/greet/greet.go").is_file());
    assert!(!dir.join("nodes/v1/greet/greet.mjs").exists());
    let enabled = |dir: &std::path::Path| -> Vec<String> {
        let raw = std::fs::read_to_string(dir.join("blok.json")).unwrap();
        let cfg: Value = serde_json::from_str(&raw).unwrap();
        cfg["runtimes"]["enabled"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect()
    };
    assert!(!enabled(&dir).contains(&"runtime.nodejs".to_owned()));

    // The auth block ships Node.js handlers: ejecting it declares the runtime they run on, once.
    let auth = run_args(&dir, &["add", "block", "@blok/auth", "--db", "sql"], &probe)
        .await
        .unwrap();
    assert!(
        auth.contains("Enabled runtime.nodejs in blok.json"),
        "{auth}"
    );
    assert!(enabled(&dir).contains(&"runtime.nodejs".to_owned()));
    let teams = run_args(
        &dir,
        &["add", "block", "@blok/teams", "--db", "sql"],
        &probe,
    )
    .await
    .unwrap();
    assert!(!teams.contains("Enabled"), "{teams}");
}

/// ADR 0022: `check` says when unfinished dev runs started on an earlier version of a workflow.
#[tokio::test]
async fn check_notes_unfinished_dev_runs_that_started_on_an_earlier_workflow() {
    let dir = fresh_dir("stale-plan");
    let probe = every_toolchain_probe();
    run_args(&dir, &["init", ".", "--runtimes", "runtime.wasi"], &probe)
        .await
        .unwrap();
    let clean = run_args(&dir, &["check"], &probe).await.unwrap();
    assert!(!clean.contains("Note:"), "{clean}");

    let plan = json!({ "root": "workflows/old@1", "workflows": { "workflows/old@1": {
        "id": "workflows/old@1", "workflow": { "name": "Old", "steps": [] }, "requestShape": null
    } } });
    let dsn = dev_sqlite(&dir);
    sql_rows(
        &dsn,
        "INSERT INTO blok_workflow_plans (plan_hash, workflow_id, ir_json, created_at_ms)
         VALUES ('h1', 'workflows/old@1', $1, 1)",
        vec![Value::String(plan.to_string())],
    )
    .await;
    sql_rows(
        &dsn,
        "INSERT INTO blok_runs (run_id, workflow_id, status, input_json, created_at_ms,
         updated_at_ms, plan_hash) VALUES ('r1', 'workflows/old@1', 'waiting', '{}', 1, 1, 'h1')",
        vec![],
    )
    .await;
    let noted = run_args(&dir, &["check"], &probe).await.unwrap();
    assert!(
        noted.contains("Note: 1 unfinished run(s) of workflows/old@1"),
        "{noted}"
    );
}

#[tokio::test]
async fn new_node_never_overwrites_a_node_with_the_same_name() {
    let dir = fresh_dir("same-name");
    let probe = every_toolchain_probe();
    run_args(
        &dir,
        &["init", ".", "--runtimes", "runtime.python3"],
        &probe,
    )
    .await
    .unwrap();
    let new_node = |id: &'static str| {
        let dir = dir.clone();
        let probe = every_toolchain_probe();
        async move { run_args(&dir, &["new", "node", id, "--runtime", "python3"], &probe).await }
    };
    new_node("tasks/list@1").await.unwrap();
    let tasks = dir.join("nodes/v1/list/list.contract.json");
    let before = std::fs::read_to_string(&tasks).unwrap();

    // Another domain's `list` goes to its domain folder instead of replacing tasks/list@1.
    let teams = new_node("teams/list@1").await.unwrap();
    assert!(
        teams.contains("nodes/v1/teams/list/list.contract.json"),
        "{teams}"
    );
    assert_eq!(std::fs::read_to_string(&tasks).unwrap(), before);

    let again = new_node("tasks/list@1").await.unwrap_err();
    assert_eq!(again.code, "node_already_exists");
    assert_eq!(std::fs::read_to_string(&tasks).unwrap(), before);
    let check = run_args(&dir, &["check"], &probe).await.unwrap();
    assert!(check.contains("against 3 contract(s)"), "{check}");
}

fn dev_sqlite(dir: &Path) -> String {
    format!(
        "sqlite://{}?mode=rwc",
        dir.join(".blok/dev.sqlite").display()
    )
}

/// Rows of one statement run against `dsn`, the way a block handler's `ctx.sql` sees them.
async fn sql_rows(dsn: &str, sql: &str, params: Vec<Value>) -> Vec<serde_json::Map<String, Value>> {
    use blok_engine::{SqlGateway, SqlStatement};
    let store = blok_store_sql::SqlStore::connect(dsn).await.unwrap();
    let statement = SqlStatement {
        sql: sql.to_owned(),
        params,
        expect: None,
    };
    store.run(&[statement]).await.unwrap().remove(0).rows
}

/// One `blokctl serve` replica as a real process; killed on drop like a replaced container.
struct Replica {
    child: std::process::Child,
    log: PathBuf,
    base: String,
}

impl Drop for Replica {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Replica {
    async fn start(dir: &Path, dsn: &str, secret: &str) -> Self {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let log = std::env::temp_dir().join(format!("blok-serve-replica-{port}.log"));
        let child = Command::new(env!("CARGO_BIN_EXE_blokctl"))
            .arg("--cwd")
            .arg(dir)
            .args(["serve", "--host", "127.0.0.1", "--port", &port.to_string()])
            .args(["--db", dsn, "--workers"])
            .env("BLOK_JWT_SECRET", secret)
            .env("BLOK_CONN_jwt__secret", secret)
            .env_remove("DATABASE_URL")
            .stdout(std::process::Stdio::null())
            .stderr(std::fs::File::create(&log).unwrap())
            .spawn()
            .unwrap();
        let mut replica = Self {
            child,
            log,
            base: format!("http://127.0.0.1:{port}"),
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_mins(1);
        while std::time::Instant::now() < deadline {
            assert!(
                replica.child.try_wait().unwrap().is_none(),
                "blokctl serve exited:\n{}",
                replica.log()
            );
            let health = reqwest::get(format!("{}/health", replica.base)).await;
            if health.is_ok_and(|res| res.status().is_success()) {
                return replica;
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        panic!("blokctl serve never became healthy:\n{}", replica.log());
    }

    fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    async fn call(
        &self,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: Value,
    ) -> (u16, Value) {
        let method = reqwest::Method::from_bytes(method.as_bytes()).unwrap();
        let mut req = reqwest::Client::new().request(method, format!("{}{path}", self.base));
        if let Some(token) = token {
            req = req.bearer_auth(token);
        }
        if !body.is_null() {
            req = req.json(&body);
        }
        let res = req.send().await.unwrap();
        let status = res.status().as_u16();
        (status, res.json().await.unwrap_or(Value::Null))
    }
}

#[tokio::test]
async fn serve_replicas_share_block_rows_through_the_project_database() {
    let dir = fresh_dir("serve-replicas");
    let probe = FakeBinaryProbe::new(HostOs::MacOs).with_binary("bun", "1.4.5");
    run_args(&dir, &["init", ".", "--runtimes", "runtime.bun"], &probe)
        .await
        .unwrap();
    for block in ["@blok/auth", "@blok/teams"] {
        run_args(&dir, &["add", "block", block, "--db", "sql"], &probe)
            .await
            .unwrap();
    }
    let login_wf = dir.join("workflows/v1/auth/login/login.json");
    let login_src = std::fs::read_to_string(&login_wf).unwrap();
    std::fs::write(
        &login_wf,
        login_src.replace(r#""allowSignup": false"#, r#""allowSignup": true"#),
    )
    .unwrap();
    // A database of its own when the environment provides a Postgres, else one SQLite file both
    // replicas open.
    let own = match std::env::var("BLOK_TEST_POSTGRES_URL") {
        Ok(admin) => {
            let name = format!("blok_replicas_{}", std::process::id());
            let own = blok_store_sql::ScratchDatabase::create(&admin, &name).await;
            Some(own.unwrap())
        }
        Err(_) => None,
    };
    let dsn = own.as_ref().map_or_else(
        || format!("sqlite://{}?mode=rwc", dir.join("shared.sqlite").display()),
        |own| own.url().to_owned(),
    );
    let secret = "replica-test-secret-0123456789abcdef";
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let creds = json!({ "email": format!("twin-{nanos}@blok.dev"), "password": "pw-pw-pw-pw" });

    let a = Replica::start(&dir, &dsn, secret).await;
    let b = Replica::start(&dir, &dsn, secret).await;
    let (status, session) = a.call("POST", "/auth/login", None, creds.clone()).await;
    assert_eq!(status, 200, "{session}\n{}", a.log());
    let user = session["userId"].as_str().unwrap().to_owned();
    let token = session["token"].as_str().unwrap().to_owned();
    assert!(!token.starts_with("dev:"), "{token}");

    // B never saw the sign-up: it finds A's row instead of signing the email up again.
    let (status, again) = b.call("POST", "/auth/login", None, creds.clone()).await;
    assert_eq!(
        (status, again["userId"].as_str()),
        (200, Some(user.as_str())),
        "{}",
        b.log()
    );
    let (status, me) = b.call("GET", "/auth/me", Some(&token), Value::Null).await;
    assert_eq!(
        (status, me["subject"].as_str()),
        (200, Some(user.as_str())),
        "{me}"
    );
    let (status, team) = b
        .call(
            "POST",
            "/teams",
            Some(&token),
            json!({ "name": "Replica Team" }),
        )
        .await;
    assert_eq!(status, 201, "{team}\n{}", b.log());
    let team_id = team["teamId"].as_str().unwrap().to_owned();

    // A fresh replica in place of B still has the user and the team.
    drop(b);
    let c = Replica::start(&dir, &dsn, secret).await;
    let (status, back) = c.call("POST", "/auth/login", None, creds).await;
    assert_eq!(
        (status, back["userId"].as_str()),
        (200, Some(user.as_str())),
        "{}",
        c.log()
    );
    let owner = sql_rows(
        &dsn,
        "SELECT owner_id FROM blok_teams WHERE id = $1",
        vec![json!(team_id)],
    )
    .await;
    assert_eq!(owner[0]["owner_id"], json!(user));
    assert!(!dir.join(".blok/blocks.sqlite").exists());
    drop((a, c));
    let _ = std::fs::remove_dir_all(&dir);
    if let Some(own) = own {
        own.drop_database().await.unwrap();
    }
}

const CHARGE_CONTRACT: &str = r#"{
  "id": "pay/charge@1",
  "description": "Records one charge of an order step and returns how many that step has.",
  "effects": ["db"],
  "errors": [],
  "input": { "type": "object", "properties": { "order": { "type": "string" }, "step": { "type": "string" } }, "required": ["order", "step"], "additionalProperties": false },
  "output": { "type": "object", "properties": { "n": { "type": "integer" } }, "required": ["n"], "additionalProperties": false }
}"#;

const CHARGE_JS: &str = r#"
export default async function execute(input, ctx) {
  await ctx.sql("CREATE TABLE IF NOT EXISTS charges (order_id TEXT NOT NULL, step TEXT NOT NULL)");
  await ctx.sql("INSERT INTO charges (order_id, step) VALUES ($1, $2)", [input.order, input.step]);
  const { rows } = await ctx.sql(
    "SELECT COUNT(*) AS n FROM charges WHERE order_id = $1 AND step = $2",
    [input.order, input.step],
  );
  return { n: Number(rows[0].n) };
}
"#;

const SLOW_CONTRACT: &str = r#"{
  "id": "pay/slow@1",
  "description": "Waits, so the process can be killed in the middle of the run.",
  "effects": [],
  "errors": [],
  "input": { "type": "object", "properties": { "ms": { "type": "integer" } }, "required": ["ms"], "additionalProperties": false },
  "output": { "type": "object", "properties": { "waited": { "type": "integer" } }, "required": ["waited"], "additionalProperties": false }
}"#;

const SLOW_JS: &str = r"
export default async function execute(input) {
  await new Promise((done) => setTimeout(done, input.ms));
  return { waited: input.ms };
}
";

const PAY_WORKFLOW: &str = r#"{
  "name": "Pay",
  "version": "1.0.0",
  "trigger": { "http": { "method": "POST", "path": "/pay", "status": 200 } },
  "steps": [
    { "name": "first", "node": "pay/charge@1", "inputs": { "order": "${request.body.order}", "step": "first" } },
    { "name": "pause", "node": "pay/slow@1", "inputs": { "ms": 5000 } },
    { "name": "second", "node": "pay/charge@1", "inputs": { "order": "${request.body.order}", "step": "second" } }
  ],
  "result": { "first": "${first.n}", "second": "${second.n}" }
}"#;

/// Polls `sql` until its one row's `n` reaches `want`, for up to `secs`.
async fn wait_for_count(dsn: &str, sql: &str, params: &[Value], want: i64, secs: u64) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    while std::time::Instant::now() < deadline {
        let rows = sql_rows(dsn, sql, params.to_vec()).await;
        if rows[0]["n"].as_i64() >= Some(want) {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    false
}

/// A replica killed with SIGKILL in the middle of a durable run: once its lease runs out, another
/// replica's workers finish the run, and the effect the first one recorded is not repeated.
#[tokio::test]
async fn serve_replicas_finish_a_run_whose_process_was_killed_without_repeating_an_effect() {
    let dir = fresh_dir("serve-replicas-kill");
    let probe = FakeBinaryProbe::new(HostOs::MacOs).with_binary("bun", "1.4.5");
    run_args(&dir, &["init", ".", "--runtimes", "runtime.bun"], &probe)
        .await
        .unwrap();
    for (path, body) in [
        ("nodes/v1/charge/charge.contract.json", CHARGE_CONTRACT),
        ("nodes/v1/charge/charge.mjs", CHARGE_JS),
        ("nodes/v1/slow/slow.contract.json", SLOW_CONTRACT),
        ("nodes/v1/slow/slow.mjs", SLOW_JS),
        ("workflows/v1/pay/pay.json", PAY_WORKFLOW),
    ] {
        let path = dir.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    let dsn = std::env::var("BLOK_TEST_POSTGRES_URL")
        .unwrap_or_else(|_| format!("sqlite://{}?mode=rwc", dir.join("shared.sqlite").display()));
    let secret = "replica-test-secret-0123456789abcdef";
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let order = format!("order-{nanos}");
    let mine = vec![json!(format!("%{order}%"))];
    let journaled = "SELECT COUNT(*) AS n FROM blok_run_steps WHERE run_id IN \
                     (SELECT run_id FROM blok_runs WHERE input_json LIKE $1)";

    let a = Replica::start(&dir, &dsn, secret).await;
    let url = format!("{}/pay", a.base);
    let body = json!({ "order": order });
    let call =
        tokio::spawn(async move { reqwest::Client::new().post(url).json(&body).send().await });
    assert!(
        wait_for_count(&dsn, journaled, &mine, 1, 30).await,
        "the first charge was never journaled:\n{}",
        a.log()
    );
    drop(a);
    assert!(call.await.unwrap().is_err(), "the killed replica answered");

    let b = Replica::start(&dir, &dsn, secret).await;
    let done =
        "SELECT COUNT(*) AS n FROM blok_runs WHERE input_json LIKE $1 AND status = 'completed'";
    assert!(
        wait_for_count(&dsn, done, &mine, 1, 60).await,
        "no replica finished the run:\n{}",
        b.log()
    );
    let charges = sql_rows(
        &dsn,
        "SELECT step, COUNT(*) AS n FROM charges WHERE order_id = $1 GROUP BY step ORDER BY step",
        vec![json!(order)],
    )
    .await;
    let counts: Vec<(Value, Value)> = charges
        .iter()
        .map(|row| (row["step"].clone(), row["n"].clone()))
        .collect();
    assert_eq!(
        counts,
        vec![(json!("first"), json!(1)), (json!("second"), json!(1))]
    );
    drop(b);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn upgrade_block_moves_a_pre_adr_0020_sql_block_to_the_project_database() {
    let dir = fresh_dir("upgrade-legacy-auth");
    let probe = FakeBinaryProbe::new(HostOs::MacOs).with_binary("bun", "1.4.5");
    run_args(&dir, &["init", ".", "--runtimes", "runtime.bun"], &probe)
        .await
        .unwrap();
    // What `blokctl add block @blok/auth --db sql` ejected before ADR 0020.
    let current = blok_registry::find_builtin_block("@blok/auth").unwrap();
    let mut legacy = current.clone();
    legacy.version = "1.0.0".to_owned();
    // The files 1.x had: three nodes and three workflows, no migrations.
    legacy.files = current
        .files_for("memory")
        .into_iter()
        .filter(|f| {
            [
                "verify-credentials/",
                "/refresh/",
                "profile/",
                "/login/",
                "/me/",
            ]
            .iter()
            .any(|n| f.relative_path.contains(n))
        })
        .collect();
    legacy.adapter_files.clear();
    blok_registry::add_block(&dir, &legacy, "sql", false).unwrap();
    let login_wf = dir.join("workflows/v1/auth/login/login.json");
    let login_src = std::fs::read_to_string(&login_wf).unwrap();
    std::fs::write(
        &login_wf,
        login_src.replace(r#""allowSignup": false"#, r#""allowSignup": true"#),
    )
    .unwrap();
    let creds = r#"{"body":{"email":"old@b.dev","password":"pw-pw-pw-pw"}}"#;
    run_wf_json(&dir, "workflows/auth/login@1", creds, &probe).await;
    assert!(dir.join(".blok/blocks.sqlite").is_file());

    let out = run_args(&dir, &["upgrade", "block", "@blok/auth"], &probe)
        .await
        .unwrap();
    assert!(
        out.contains("(1.0.0 -> 3.8.0)") && out.contains(" 0 conflict(s)"),
        "{out}"
    );
    assert!(out.contains("are not copied"), "{out}");
    run_args(&dir, &["check"], &probe).await.unwrap();
    // Upgrading again (3.x -> 3.x) moves no rows, so it says nothing about them.
    let again = run_args(&dir, &["upgrade", "block", "@blok/auth"], &probe)
        .await
        .unwrap();
    assert!(!again.contains("are not copied"), "{again}");

    // The sign-up edit survived the merge, and the new row lands in the project database.
    let login = run_wf_json(&dir, "workflows/auth/login@1", creds, &probe).await;
    let users = sql_rows(
        &dev_sqlite(&dir),
        "SELECT id FROM blok_auth_users WHERE email = $1",
        vec![json!("old@b.dev")],
    )
    .await;
    assert_eq!(users[0]["id"], login["userId"]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The starter handlers in `nodes/v1/greet/` (every file but the contract and its test).
fn greet_handlers(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir.join("nodes/v1/greet"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| Path::new(n).extension().is_none_or(|e| e != "json"))
        .collect();
    names.sort();
    names
}

fn enabled_runtimes(dir: &Path) -> Vec<String> {
    let blok: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("blok.json")).unwrap()).unwrap();
    blok["runtimes"]["enabled"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect()
}

#[tokio::test]
async fn init_force_in_another_language_leaves_one_starter_handler() {
    let dir = fresh_dir("init-force-lang");
    let probe = every_toolchain_probe();
    run_args(&dir, &["init", ".", "--runtimes", "runtime.nodejs"], &probe)
        .await
        .unwrap();
    assert_eq!(greet_handlers(&dir), ["greet.mjs"]);
    for (runtime, handler) in [
        ("runtime.python3", "greet.py"),
        ("runtime.go", "greet.go"),
        ("runtime.bun", "greet.ts"),
    ] {
        let out = run_args(
            &dir,
            &["init", ".", "--runtimes", runtime, "--force"],
            &probe,
        )
        .await
        .unwrap();
        assert_eq!(greet_handlers(&dir), [handler], "{out}");
        assert_eq!(enabled_runtimes(&dir), [runtime]);
        run_args(&dir, &["check"], &probe).await.unwrap();
    }

    // A starter the developer edited is never deleted: it stays, and init says so.
    let edited = dir.join("nodes/v1/greet/greet.ts");
    std::fs::write(
        &edited,
        "// mine\nexport default async () => ({ greeting: \"hi\" });\n",
    )
    .unwrap();
    let out = run_args(
        &dir,
        &["init", ".", "--runtimes", "runtime.python3", "--force"],
        &probe,
    )
    .await
    .unwrap();
    assert_eq!(greet_handlers(&dir), ["greet.py", "greet.ts"]);
    assert!(
        std::fs::read_to_string(&edited)
            .unwrap()
            .contains("// mine")
    );
    assert!(out.contains("nodes/v1/greet/greet.ts"), "{out}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn init_with_a_compiled_runtime_writes_only_its_starter() {
    let probe = every_toolchain_probe();
    for (runtime, handler) in [
        ("runtime.go", "greet.go"),
        ("runtime.rust", "greet.rs"),
        ("runtime.java", "greet.java"),
    ] {
        let dir = fresh_dir(&format!("init-only-{handler}"));
        let out = run_args(&dir, &["init", ".", "--runtimes", runtime], &probe)
            .await
            .unwrap();
        assert_eq!(greet_handlers(&dir), [handler], "{out}");
        assert_eq!(enabled_runtimes(&dir), [runtime], "{out}");
        assert!(!out.contains("runtime.nodejs"), "{out}");
        run_args(&dir, &["check"], &probe).await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[tokio::test]
async fn check_knows_the_engines_own_nodes() {
    let dir = fresh_dir("system-nodes");
    let probe = every_toolchain_probe();
    run_args(&dir, &["init", ".", "--runtimes", "runtime.wasi"], &probe)
        .await
        .unwrap();
    let wf = json!({
        "name": "remind",
        "trigger": { "http": { "method": "POST", "path": "/remind" } },
        "steps": [
            { "name": "job", "node": "queue/enqueue@1", "inputs": { "queue": "mail", "delay": "1h" } },
            { "name": "out", "node": "data/map@1", "inputs": { "job": "${job.jobId}" } }
        ]
    });
    let wf_dir = dir.join("workflows/v1/remind");
    std::fs::create_dir_all(&wf_dir).unwrap();
    std::fs::write(wf_dir.join("remind.json"), wf.to_string()).unwrap();
    let out = run_args(&dir, &["check"], &probe).await.unwrap();
    assert!(out.starts_with("Check OK"), "{out}");
    let schema = std::fs::read_to_string(dir.join(".blok/project-workflow.schema.json")).unwrap();
    assert!(schema.contains("\"queue/enqueue@1\""), "{schema}");

    // A named query is checked too: `queries/shop/list.sql` exists, `shop/lst` does not.
    std::fs::create_dir_all(dir.join("queries/shop")).unwrap();
    std::fs::write(dir.join("queries/shop/list.sql"), "SELECT 1 AS one").unwrap();
    let list = json!({ "name": "list", "steps": [{ "name": "q", "node": "db/query@1",
        "inputs": { "query": "shop/lst" } }] });
    std::fs::create_dir_all(dir.join("workflows/v1/list")).unwrap();
    std::fs::write(dir.join("workflows/v1/list/list.json"), list.to_string()).unwrap();
    let err = run_args(&dir, &["check"], &probe).await.unwrap_err();
    assert!(
        err.message.contains("there is no queries/shop/lst.sql"),
        "{}",
        err.message
    );
}

/// BLOK-59: `BLOK_CONN_<ALIAS>__<FIELD>` is written in upper case by every deploy tool; it fills
/// connection `admin`, field `email`, and joins the fields the connections file already holds.
#[test]
fn upper_case_blok_conn_env_fills_the_lower_case_connection() {
    use blok_cli::commands::workflow::{merge_connections_from_env, stray_connection_env};
    use blok_engine::{MemorySecretStore, SecretStore};

    let mut store = MemorySecretStore::new();
    store.insert(
        "my-db",
        BTreeMap::from([("url".to_owned(), "postgres://file".to_owned())]),
    );
    let vars = vec![
        ("BLOK_CONN_ADMIN__EMAIL".to_owned(), "a@b.c".to_owned()),
        ("BLOK_CONN_ADMIN__API_KEY".to_owned(), "k".to_owned()),
        ("BLOK_CONN_MY_DB__TOKEN".to_owned(), "t".to_owned()),
        ("BLOK_CONN_resend__apiKey".to_owned(), "re".to_owned()),
    ];
    merge_connections_from_env(&mut store, vars);
    let admin = store.resolve_connection("admin").unwrap();
    assert_eq!(admin.get("email").map(String::as_str), Some("a@b.c"));
    assert_eq!(admin.get("apiKey").map(String::as_str), Some("k"));
    let db = store.resolve_connection("my-db").unwrap();
    assert_eq!(db.get("url").map(String::as_str), Some("postgres://file"));
    assert_eq!(db.get("token").map(String::as_str), Some("t"));
    let resend = store.resolve_connection("resend").unwrap();
    assert_eq!(resend.get("apiKey").map(String::as_str), Some("re"));

    // `doctor` names a BLOK_CONN_* variable no workflow binds and no connection file holds.
    let dir = fresh_dir("blok59");
    std::fs::create_dir_all(dir.join("workflows/v1/hello")).unwrap();
    std::fs::write(
        dir.join("workflows/v1/hello/hello.json"),
        json!({
            "name": "hello", "version": "1",
            "trigger": { "http": { "method": "POST", "path": "/hello" } },
            "steps": [{ "name": "say", "node": "http/request@1", "connect": { "auth": "admin" },
                        "inputs": { "url": "https://example.com" } }]
        })
        .to_string(),
    )
    .unwrap();
    let warnings = stray_connection_env(
        &dir,
        vec![
            ("BLOK_CONN_ADMIN__EMAIL".to_owned(), "x".to_owned()),
            ("BLOK_CONN_ADMNI__EMAIL".to_owned(), "x".to_owned()),
            ("BLOK_CONN_JWT__SECRET".to_owned(), "x".to_owned()),
            ("PATH".to_owned(), "/bin".to_owned()),
        ],
    );
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].contains("BLOK_CONN_ADMNI__EMAIL"),
        "{warnings:?}"
    );
}

/// Without a sign-in, `cloud deploy` and `cloud logs` say to sign in: `az login` is the operator's
/// way, behind `--direct` (BLOK-234).
#[test]
fn cloud_commands_ask_for_a_sign_in_not_for_azure() {
    let home = std::env::temp_dir().join(format!("blok-cloud-sign-in-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    let blokctl = |dir: &std::path::Path, args: &[&str]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_blokctl"))
            .args(args)
            .current_dir(dir)
            .env("HOME", &home)
            .env_remove("BLOK_CLOUD_TOKEN")
            .env_remove("BLOK_CLOUD_URL")
            .output()
            .unwrap()
    };
    let made = blokctl(&home, &["new", "guest", "--blueprint", "api"]);
    assert!(made.status.success(), "{made:?}");
    let app = home.join("guest");
    for args in [&["cloud", "deploy"][..], &["cloud", "logs"]] {
        let out = blokctl(&app, args);
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(!out.status.success(), "{args:?}: {said}");
        assert!(said.contains("log in first"), "{args:?}: {said}");
        assert!(said.contains("blokctl cloud login"), "{args:?}: {said}");
        assert!(!said.contains("az login"), "{args:?}: {said}");
    }
    let _ = std::fs::remove_dir_all(&home);
}
