//! Wave 1 architectural tests:
//! 1. Declarative `AuthPolicy` (`401`, `403`, `200`, `${auth.*}`, fail-closed boot, static check, `OpenAPI`).
//! 2. Managed Connections (`S10`) isolated outside `process.env` and `Span`.
//! 3. DBOS-style `RunJournal` step memoization (skip re-executing completed steps on replay).
//! 4. Static `transaction` block effect gate rejecting external/network effects at build time.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines
)]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use blok_domain::{
    AuthMode, AuthPolicy, BlokError, ConnectionRequirement, Entry, HttpMethod, HttpTrigger,
    JsonSchema, NodeContract, OrderedInputs, Principal, Step, TransactionEntry, Trigger, Workflow,
};
use blok_engine::{
    CallOptions, EngineBuilder, MemorySecretStore, NodeContext, NodeHandler, RunJournal,
    SecretStore, SpanSink,
};
use blok_http::{
    AnswerOptions, Authenticator, HeaderValue, HttpRequest, answer, http_binding, openapi_document,
    validate_auth_bindings,
};
use blok_store_memory::MemoryStore;
use serde_json::{Value, json};

struct BearerAuthenticator;

#[async_trait]
impl Authenticator for BearerAuthenticator {
    async fn authenticate(&self, req: &HttpRequest) -> Option<Principal> {
        let token = req.headers.get("authorization")?.first()?;
        match token {
            "Bearer admin-token" => Some(Principal {
                subject: "usr_admin".to_owned(),
                tenant_id: Some("org_acme".to_owned()),
                roles: vec!["admin".to_owned()],
                scopes: vec!["orders:write".to_owned()],
                claims: BTreeMap::new(),
            }),
            "Bearer guest-token" => Some(Principal {
                subject: "usr_guest".to_owned(),
                tenant_id: Some("org_acme".to_owned()),
                roles: vec!["viewer".to_owned()],
                scopes: vec![],
                claims: BTreeMap::new(),
            }),
            _ => None,
        }
    }
}

struct WhoAmINode(NodeContract);

#[async_trait]
impl NodeHandler for WhoAmINode {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        Ok(json!({
            "subject": input["subject"],
            "tenant": input["tenant"]
        }))
    }
}

struct StripeChargeNode {
    contract: NodeContract,
    calls: Arc<AtomicU32>,
}

#[async_trait]
impl NodeHandler for StripeChargeNode {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let key = ctx.connection("stripe", "apiKey").ok_or_else(|| {
            BlokError::unexpected("missing injected stripe key", &self.contract.id)
        })?;
        Ok(json!({
            "receiptId": format!("rc_{}", input["amount"]),
            "usedKeyPrefix": &key[..7]
        }))
    }
}

#[derive(Default)]
struct SpanCollector(Mutex<Vec<blok_domain::Span>>);

impl SpanSink for SpanCollector {
    fn record(&self, span: blok_domain::Span) {
        self.0.lock().unwrap().push(span);
    }
}

fn whoami_contract() -> NodeContract {
    let mut in_props = BTreeMap::new();
    in_props.insert("subject".to_owned(), JsonSchema::kind("string"));
    in_props.insert("tenant".to_owned(), JsonSchema::kind("string"));
    let mut out_props = BTreeMap::new();
    out_props.insert("subject".to_owned(), JsonSchema::kind("string"));
    out_props.insert("tenant".to_owned(), JsonSchema::kind("string"));
    NodeContract::new(
        "auth/whoami@1",
        JsonSchema::object(in_props, vec!["subject".to_owned(), "tenant".to_owned()]),
        JsonSchema::object(out_props, vec!["subject".to_owned(), "tenant".to_owned()]).closed(),
    )
}

fn stripe_contract() -> NodeContract {
    let mut in_props = BTreeMap::new();
    in_props.insert("amount".to_owned(), JsonSchema::kind("integer"));
    let mut out_props = BTreeMap::new();
    out_props.insert("receiptId".to_owned(), JsonSchema::kind("string"));
    out_props.insert("usedKeyPrefix".to_owned(), JsonSchema::kind("string"));
    let mut c = NodeContract::new(
        "stripe/charge@1",
        JsonSchema::object(in_props, vec!["amount".to_owned()]),
        JsonSchema::object(
            out_props,
            vec!["receiptId".to_owned(), "usedKeyPrefix".to_owned()],
        )
        .closed(),
    );
    c.effects = vec!["payments:charge".to_owned()];
    c.connections.insert(
        "stripe".to_owned(),
        ConnectionRequirement {
            provider: "stripe".to_owned(),
            optional: false,
        },
    );
    c
}

#[tokio::test]
async fn declarative_auth_enforces_401_403_200_fail_closed_and_openapi() {
    let wf = Workflow {
        input: None,
        schema: None,
        name: "WhoAmI".to_owned(),
        description: Some("Returns authenticated user".to_owned()),
        version: Some("1.0.0".to_owned()),
        trigger: Some(Trigger {
            http: Some(HttpTrigger {
                form: None,
                lines: None,
                frames: None,
                max_body_bytes: None,
                require_body: false,
                from_any_site: false,
                error_body: None,
                live: None,
                stream: None,
                refused: None,
                cors: None,
                named_limit: false,
                aliases: vec![],
                query: None,
                body: None,
                idempotency: None,
                rate_limit: None,
                method: HttpMethod::Get,
                path: "/me".to_owned(),
                accept: None,
                status: Some(200),
                errors: BTreeMap::new(),
                signature: None,
                auth: Some(AuthPolicy {
                    mode: AuthMode::Required,
                    roles: vec!["admin".to_owned()],
                    scopes: vec!["orders:write".to_owned()],
                    verify: None,
                    access: None,
                    header: None,
                }),
            }),
            ..Trigger::default()
        }),
        steps: vec![Entry::Step(Step {
            name: "who".to_owned(),
            node: "auth/whoami@1".to_owned(),
            inputs: OrderedInputs::from([
                ("subject".to_owned(), json!("${auth.subject}")),
                ("tenant".to_owned(), json!("${auth.tenantId}")),
            ]),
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

    let (engine, shapes) = EngineBuilder::new()
        .node(Arc::new(WhoAmINode(whoami_contract())))
        .workflow("workflows/me@1", wf.clone())
        .build()
        .unwrap();

    let binding = http_binding("workflows/me@1", &wf, &BTreeMap::new())
        .unwrap()
        .unwrap();

    // Fail-closed boot check when no Authenticator is supplied
    assert!(validate_auth_bindings(std::slice::from_ref(&binding), None).is_err());

    let auth: Arc<dyn Authenticator> = Arc::new(BearerAuthenticator);
    assert!(validate_auth_bindings(std::slice::from_ref(&binding), Some(&auth)).is_ok());

    let opts = AnswerOptions {
        authenticate: Some(auth),
        ..AnswerOptions::default()
    };

    // No token -> 401
    let unauth = answer(&binding, &engine, &HttpRequest::default(), &opts).await;
    assert_eq!(unauth.status, 401);
    assert_eq!(unauth.body["error"], "unauthenticated");

    // Wrong role/scope -> 403
    let mut guest_req = HttpRequest::default();
    guest_req.headers.insert(
        "authorization".to_owned(),
        HeaderValue::Single("Bearer guest-token".to_owned()),
    );
    let forbidden = answer(&binding, &engine, &guest_req, &opts).await;
    assert_eq!(forbidden.status, 403);
    assert_eq!(forbidden.body["error"], "forbidden");

    // Valid principal -> 200 with ${auth.*} wired safely
    let mut admin_req = HttpRequest::default();
    admin_req.headers.insert(
        "authorization".to_owned(),
        HeaderValue::Single("Bearer admin-token".to_owned()),
    );
    let ok = answer(&binding, &engine, &admin_req, &opts).await;
    assert_eq!(ok.status, 200);
    assert_eq!(
        ok.body,
        json!({ "subject": "usr_admin", "tenant": "org_acme" })
    );

    // OpenAPI 3.1 carries bearerAuth securitySchemes + 401/403
    let doc = openapi_document(
        "Test API",
        "1.0.0",
        &[("workflows/me@1".to_owned(), wf)],
        &shapes,
    );
    assert_eq!(doc["openapi"], "3.1.0");
    assert!(doc["components"]["securitySchemes"]["bearerAuth"].is_object());
    assert!(doc["paths"]["/me"]["get"]["responses"]["401"].is_object());
    assert!(doc["paths"]["/me"]["get"]["responses"]["403"].is_object());
}

#[test]
fn static_checker_rejects_auth_placeholder_on_public_route() {
    let wf = Workflow {
        input: None,
        schema: None,
        name: "PublicLeak".to_owned(),
        description: None,
        version: Some("1.0.0".to_owned()),
        trigger: Some(Trigger {
            http: Some(HttpTrigger {
                form: None,
                lines: None,
                frames: None,
                max_body_bytes: None,
                require_body: false,
                from_any_site: false,
                error_body: None,
                live: None,
                stream: None,
                refused: None,
                cors: None,
                named_limit: false,
                aliases: vec![],
                query: None,
                body: None,
                idempotency: None,
                rate_limit: None,
                method: HttpMethod::Get,
                path: "/public".to_owned(),
                accept: None,
                status: None,
                errors: BTreeMap::new(),
                signature: None,
                auth: None,
            }),
            ..Trigger::default()
        }),
        steps: vec![Entry::Step(Step {
            name: "who".to_owned(),
            node: "auth/whoami@1".to_owned(),
            inputs: OrderedInputs::from([
                ("subject".to_owned(), json!("${auth.subject}")),
                ("tenant".to_owned(), json!("org_1")),
            ]),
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

    let err = EngineBuilder::new()
        .node(Arc::new(WhoAmINode(whoami_contract())))
        .workflow("workflows/public@1", wf)
        .build()
        .unwrap_err();
    assert!(err.iter().any(|p| p.contains("auth.mode")));
}

#[tokio::test]
async fn managed_connections_and_durable_journal_replay_work_end_to_end() {
    let calls = Arc::new(AtomicU32::new(0));
    let spans = Arc::new(SpanCollector::default());
    let journal = Arc::new(MemoryStore::new());

    let mut secrets = MemorySecretStore::new();
    secrets.insert(
        "prod-stripe",
        BTreeMap::from([("apiKey".to_owned(), "sk_live_not_in_env_12345".to_owned())]),
    );

    let wf = Workflow {
        input: None,
        schema: None,
        name: "Pay".to_owned(),
        description: None,
        version: Some("1.0.0".to_owned()),
        trigger: None,
        steps: vec![Entry::Step(Step {
            name: "charge".to_owned(),
            node: "stripe/charge@1".to_owned(),
            inputs: OrderedInputs::from([("amount".to_owned(), json!("${request.body.amount}"))]),
            connect: BTreeMap::from([("stripe".to_owned(), "prod-stripe".to_owned())]),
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

    let (engine, _) = EngineBuilder::new()
        .node(Arc::new(StripeChargeNode {
            contract: stripe_contract(),
            calls: Arc::clone(&calls),
        }))
        .workflow("workflows/pay@1", wf)
        .secrets(Arc::new(secrets) as Arc<dyn SecretStore>)
        .span_sink(Arc::clone(&spans) as Arc<dyn SpanSink>)
        .journal(Arc::clone(&journal) as Arc<dyn RunJournal>)
        .build()
        .unwrap();

    // First run executes the Stripe node once and saves to journal
    let opts = CallOptions {
        run_id: Some("run_42".to_owned()),
        ..CallOptions::default()
    };
    let out1 = engine
        .call_with_options(
            "workflows/pay@1",
            json!({ "body": { "amount": 5000 } }),
            opts.clone(),
        )
        .await
        .unwrap();
    assert_eq!(
        out1,
        json!({ "receiptId": "rc_5000", "usedKeyPrefix": "sk_live" })
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Replay with same run_id skips executing Stripe again (DBOS memoization!)
    let out2 = engine
        .call_with_options(
            "workflows/pay@1",
            json!({ "body": { "amount": 5000 } }),
            opts,
        )
        .await
        .unwrap();
    assert_eq!(out2, out1);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Secrets never leak into recorded spans
    let serialized_spans = serde_json::to_string(&*spans.0.lock().unwrap()).unwrap();
    assert!(!serialized_spans.contains("sk_live_not_in_env_12345"));
}

#[test]
fn static_checker_blocks_external_effects_inside_transaction_and_unbound_connections() {
    let wf = Workflow {
        input: None,
        schema: None,
        name: "BadTx".to_owned(),
        description: None,
        version: Some("1.0.0".to_owned()),
        trigger: None,
        steps: vec![Entry::Transaction(TransactionEntry {
            transaction: "db".to_owned(),
            steps: vec![Entry::Step(Step {
                name: "charge".to_owned(),
                node: "stripe/charge@1".to_owned(),
                inputs: OrderedInputs::from([("amount".to_owned(), json!(100))]),
                connect: BTreeMap::new(), // missing!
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
        })],
        result: None,
        response: None,
        tags: std::collections::BTreeMap::new(),
        timeout: None,
        never_store: false,
        continuous: false,
    };

    let problems = EngineBuilder::new()
        .node(Arc::new(StripeChargeNode {
            contract: stripe_contract(),
            calls: Arc::new(AtomicU32::new(0)),
        }))
        .workflow("workflows/bad_tx@1", wf)
        .build()
        .unwrap_err();

    assert!(problems.iter().any(|p| p.contains("transaction block")));
    assert!(
        problems
            .iter()
            .any(|p| p.contains("requires connection \"stripe\""))
    );
}

#[tokio::test]
async fn jwt_hs256_authenticator_validates_signature_exp_nbf_and_rejects_alg_none() {
    use blok_engine::FixedClock;
    use blok_http::{JwtHs256Authenticator, sign_jwt_hs256};

    let clock = Arc::new(FixedClock::new(1_700_000_000_000));
    let auth = JwtHs256Authenticator::new(b"top-secret".to_vec()).with_clock(clock);

    // Valid token with roles, tenant_id, and scope
    let valid = sign_jwt_hs256(
        b"top-secret",
        &json!({
            "sub": "user_7",
            "tenant_id": "acme",
            "roles": ["admin"],
            "scope": "orders:read orders:write",
            "exp": 1_700_003_600_u64,
            "nbf": 1_699_999_000_u64
        }),
    );
    let p = auth.verify_token(&valid).unwrap();
    assert_eq!(p.subject, "user_7");
    assert_eq!(p.tenant_id.as_deref(), Some("acme"));
    assert_eq!(p.roles, vec!["admin"]);
    assert_eq!(p.scopes, vec!["orders:read", "orders:write"]);

    // Wrong secret rejected
    let wrong_sig = sign_jwt_hs256(b"other-secret", &json!({ "sub": "user_7" }));
    assert!(auth.verify_token(&wrong_sig).is_none());

    // Expired token rejected
    let expired = sign_jwt_hs256(
        b"top-secret",
        &json!({ "sub": "user_7", "exp": 1_699_999_999_u64 }),
    );
    assert!(auth.verify_token(&expired).is_none());

    // Not-yet-valid token rejected
    let future = sign_jwt_hs256(
        b"top-secret",
        &json!({ "sub": "user_7", "nbf": 1_700_000_100_u64 }),
    );
    assert!(auth.verify_token(&future).is_none());

    // `alg: none` attack rejected
    assert!(
        auth.verify_token("eyJhbGciOiJub25lIn0.eyJzdWIiOiJhZG1pbiJ9.")
            .is_none()
    );

    // Float/negative/non-numeric `exp` and empty secret MUST fail closed
    let expired_float = sign_jwt_hs256(
        b"top-secret",
        &json!({ "sub": "user_7", "exp": 1_699_999_999.5_f64 }),
    );
    assert!(auth.verify_token(&expired_float).is_none());
    let bad_exp = sign_jwt_hs256(b"top-secret", &json!({ "sub": "user_7", "exp": "0" }));
    assert!(auth.verify_token(&bad_exp).is_none());
    let neg_exp = sign_jwt_hs256(b"top-secret", &json!({ "sub": "user_7", "exp": -1 }));
    assert!(auth.verify_token(&neg_exp).is_none());
    let empty_secret_auth = JwtHs256Authenticator::new(Vec::<u8>::new());
    let empty_tok = sign_jwt_hs256(b"", &json!({ "sub": "user_7" }));
    assert!(empty_secret_auth.verify_token(&empty_tok).is_none());
}

#[tokio::test]
async fn each_loop_with_durable_journal_executes_every_item_distinctly() {
    let calls = Arc::new(AtomicU32::new(0));
    let mut secrets = MemorySecretStore::new();
    secrets.insert(
        "prod-stripe",
        BTreeMap::from([("apiKey".to_owned(), "sk_live_test_12345".to_owned())]),
    );
    let journal = Arc::new(MemoryStore::new());

    let wf = Workflow {
        input: None,
        schema: None,
        name: "BatchPay".to_owned(),
        description: None,
        version: Some("1.0.0".to_owned()),
        trigger: None,
        steps: vec![Entry::Step(Step {
            until: None,
            name: "charge_each".to_owned(),
            node: "stripe/charge@1".to_owned(),
            inputs: OrderedInputs::from([("amount".to_owned(), json!("${item}"))]),
            connect: BTreeMap::from([("stripe".to_owned(), "prod-stripe".to_owned())]),
            sealed: BTreeMap::new(),
            stream: None,
            condition: None,
            each: Some("${request.body.amounts}".to_owned()),
            concurrency: Some(2),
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
    let (engine, _) = EngineBuilder::new()
        .node(Arc::new(StripeChargeNode {
            contract: stripe_contract(),
            calls: Arc::clone(&calls),
        }))
        .workflow("workflows/batch@1", wf)
        .secrets(Arc::new(secrets) as Arc<dyn SecretStore>)
        .journal(journal as Arc<dyn RunJournal>)
        .build()
        .unwrap();

    let out = engine
        .call_with_options(
            "workflows/batch@1",
            json!({ "body": { "amounts": [100, 200, 300] } }),
            CallOptions {
                run_id: Some("run_each_journal".to_owned()),
                ..CallOptions::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert_eq!(out[0]["receiptId"], "rc_100");
    assert_eq!(out[1]["receiptId"], "rc_200");
    assert_eq!(out[2]["receiptId"], "rc_300");
}

#[tokio::test]
async fn durable_wait_and_resume_preserves_authenticated_principal() {
    let journal = Arc::new(MemoryStore::new());
    let wf = Workflow {
        input: None,
        schema: None,
        name: "AuthWait".to_owned(),
        description: None,
        version: Some("1.0.0".to_owned()),
        trigger: Some(Trigger {
            http: Some(HttpTrigger {
                form: None,
                lines: None,
                frames: None,
                max_body_bytes: None,
                require_body: false,
                from_any_site: false,
                error_body: None,
                live: None,
                stream: None,
                refused: None,
                cors: None,
                named_limit: false,
                aliases: vec![],
                query: None,
                body: None,
                idempotency: None,
                rate_limit: None,
                method: HttpMethod::Post,
                path: "/auth-wait".to_owned(),
                accept: None,
                status: Some(200),
                errors: BTreeMap::new(),
                signature: None,
                auth: Some(AuthPolicy {
                    mode: AuthMode::Required,
                    roles: vec![],
                    scopes: vec![],
                    verify: None,
                    access: None,
                    header: None,
                }),
            }),
            ..Trigger::default()
        }),
        steps: vec![
            Entry::Wait(blok_domain::WaitEntry {
                name: None,
                wait: blok_domain::WaitSpec {
                    duration: Some("1ms".to_owned()),
                    until: None,
                    event: None,
                    timeout: None,
                    on_timeout: blok_domain::OnTimeout::Fail,
                },
            }),
            Entry::Step(Step {
                name: "echo".to_owned(),
                node: "auth/whoami@1".to_owned(),
                inputs: OrderedInputs::from([
                    ("subject".to_owned(), json!("${auth.subject}")),
                    ("tenant".to_owned(), json!("${auth.tenantId}")),
                ]),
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
            }),
        ],
        result: None,
        response: None,
        tags: std::collections::BTreeMap::new(),
        timeout: None,
        never_store: false,
        continuous: false,
    };

    let (engine, _) = EngineBuilder::new()
        .node(Arc::new(WhoAmINode(whoami_contract())))
        .workflow("workflows/auth-wait@1", wf)
        .journal(journal as Arc<dyn RunJournal>)
        .build()
        .unwrap();

    let principal = Principal {
        subject: "usr_wait_99".to_owned(),
        tenant_id: Some("tenant_acme".to_owned()),
        roles: vec!["user".to_owned()],
        scopes: vec![],
        claims: BTreeMap::new(),
    };
    let suspended = engine
        .call_with_options(
            "workflows/auth-wait@1",
            json!({ "body": {} }),
            CallOptions {
                run_id: Some("run_auth_wait_1".to_owned()),
                auth: Some(principal),
                ..CallOptions::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(suspended.code, blok_domain::CODE_WORKFLOW_SUSPENDED);

    // Resuming after the wait (it is re-checked) restores `auth` from RunJournal.
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let resumed = engine.resume_run("run_auth_wait_1").await.unwrap();
    assert_eq!(resumed["subject"], "usr_wait_99");
    assert_eq!(resumed["tenant"], "tenant_acme");
}

#[tokio::test]
async fn durable_run_header_never_persists_credential_headers_or_cookies() {
    use blok_engine::{REDACTED, TraceQuery, TraceStore};

    let store = Arc::new(MemoryStore::new());
    let wf = Workflow {
        input: None,
        schema: None,
        name: "Echo".to_owned(),
        description: None,
        version: Some("1.0.0".to_owned()),
        trigger: Some(Trigger {
            http: Some(HttpTrigger {
                form: None,
                lines: None,
                frames: None,
                max_body_bytes: None,
                require_body: false,
                from_any_site: false,
                error_body: None,
                live: None,
                stream: None,
                refused: None,
                cors: None,
                named_limit: false,
                aliases: vec![],
                query: None,
                body: None,
                idempotency: None,
                rate_limit: None,
                method: HttpMethod::Post,
                path: "/echo".to_owned(),
                accept: None,
                status: Some(200),
                errors: BTreeMap::new(),
                signature: None,
                auth: None,
            }),
            ..Trigger::default()
        }),
        steps: vec![Entry::Step(Step {
            name: "echo".to_owned(),
            node: "auth/whoami@1".to_owned(),
            inputs: OrderedInputs::from([
                ("subject".to_owned(), json!("${request.body.subject}")),
                ("tenant".to_owned(), json!("${request.body.tenant}")),
            ]),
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
    // Effects make the run durable, so its input is stored, and must be redacted.
    let mut contract = whoami_contract();
    contract.effects = vec!["http".to_owned()];
    let (engine, _) = EngineBuilder::new()
        .node(Arc::new(WhoAmINode(contract)))
        .workflow("workflows/echo@1", wf.clone())
        .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
        .trace_store(Arc::clone(&store) as Arc<dyn TraceStore>)
        .build()
        .unwrap();
    let binding = http_binding("workflows/echo@1", &wf, &BTreeMap::new())
        .unwrap()
        .unwrap();

    let mut req = HttpRequest {
        method: "POST".to_owned(),
        body: json!({ "subject": "usr_1", "tenant": "org_acme" }),
        ..HttpRequest::default()
    };
    for (name, value) in [
        ("authorization", "Bearer eyJhbGciOi.secret.sig"),
        ("cookie", "sid=s3cr3t-session; theme=dark"),
        ("x-api-key", "sk_live_never_store_me"),
        ("x-tenant", "org_acme"),
    ] {
        req.headers
            .insert(name.to_owned(), HeaderValue::Single(value.to_owned()));
    }
    let res = answer(&binding, &engine, &req, &AnswerOptions::default()).await;
    assert_eq!(res.status, 200);
    assert_eq!(res.body["tenant"], "org_acme");

    let runs = store
        .query_runs(&TraceQuery {
            workflow_id: None,
            ok: None,
            run_id: None,
            limit: 10,
            trace_id: None,
        })
        .await
        .unwrap();
    assert_eq!(runs.len(), 1);
    let record = store.get_run(&runs[0].run_id).await.unwrap().unwrap();
    let persisted = serde_json::to_string(&record.input).unwrap();
    for secret in ["eyJhbGciOi", "s3cr3t-session", "sk_live_never_store_me"] {
        assert!(!persisted.contains(secret), "{secret} leaked: {persisted}");
    }
    assert_eq!(record.input["headers"]["authorization"], REDACTED);
    assert_eq!(record.input["headers"]["cookie"], REDACTED);
    assert_eq!(record.input["headers"]["x-api-key"], REDACTED);
    assert_eq!(record.input["cookies"]["sid"], REDACTED);
    assert_eq!(record.input["headers"]["x-tenant"], "org_acme");
    assert_eq!(record.input["body"]["subject"], "usr_1");
}

/// BLOK-303: the document says which header takes the key, beside the Bearer token.
#[test]
fn openapi_declares_the_header_a_key_comes_in() {
    let wf: Workflow = serde_json::from_value(json!({
        "name": "orders",
        "trigger": { "http": { "method": "GET", "path": "/orders", "auth": {
            "mode": "required", "verify": "keys/verify@1", "header": "X-Api-Key" } } },
        "steps": [],
        "result": {}
    }))
    .unwrap();
    let doc = openapi_document(
        "Test API",
        "1.0.0",
        &[("workflows/orders@1".to_owned(), wf)],
        &BTreeMap::new(),
    );
    assert_eq!(
        doc["components"]["securitySchemes"],
        json!({
            "bearerAuth": { "type": "http", "scheme": "bearer" },
            "header-x-api-key": { "type": "apiKey", "in": "header", "name": "X-Api-Key" }
        })
    );
    assert_eq!(
        doc["paths"]["/orders"]["get"]["security"],
        json!([{ "header-x-api-key": [] }, { "bearerAuth": [] }])
    );
}
