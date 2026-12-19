//! A checkout written as a Rust workflow: the graph it compiles to, and the engine running it
//! with its nodes in process, through a wait for a signal, to its result or to its undo steps.
// `unused_async_trait_impl` below is newer than some supported toolchains (1.97).
#![allow(unknown_lints)]
#![allow(
    clippy::unwrap_used,
    clippy::needless_pass_by_value,
    // The nodes are async, as real ones are, though these have nothing to await.
    clippy::unused_async,
    clippy::unused_async_trait_impl
)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use blok::prelude::*;
use blok_domain::{CODE_WORKFLOW_SUSPENDED, Principal};
use blok_engine::{CallOptions, Engine, EngineBuilder, RunJournal, SignalTarget};
use blok_store_memory::MemoryStore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn record(line: String) {
    LOG.lock().unwrap().push(line);
}

/// The lines nodes wrote about one order, in order.
fn log_of(order: &str) -> Vec<String> {
    let log = LOG.lock().unwrap();
    log.iter().filter(|l| l.contains(order)).cloned().collect()
}

#[derive(Debug, Serialize, Deserialize, Shape)]
struct CheckoutBody {
    items: Vec<String>,
    cents: i64,
}

#[derive(Debug, Serialize, Deserialize, Shape)]
struct NewOrder {
    items: Vec<String>,
    cents: i64,
    customer: String,
}

#[derive(Debug, Serialize, Deserialize, Shape)]
struct Order {
    id: String,
    items: Vec<String>,
    total: i64,
}

#[derive(Debug, Serialize, Deserialize, Shape)]
struct FraudCheck {
    order: String,
}

#[derive(Debug, Serialize, Deserialize, Shape)]
struct Verdict {
    ok: bool,
}

#[derive(Debug, Serialize, Deserialize, Shape)]
struct Reserve {
    order: String,
    items: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize, Shape)]
struct Hold {
    order: String,
    cents: i64,
}

#[derive(Debug, Serialize, Deserialize, Shape)]
struct Held {
    id: String,
}

#[derive(Debug, Serialize, Deserialize, Shape)]
struct Release {
    id: String,
}

#[derive(Debug, Serialize, Deserialize, Shape)]
struct Capture {
    hold: String,
    tx: String,
}

#[derive(Debug, Serialize, Deserialize, Shape)]
struct Alert {
    order: String,
    code: String,
}

#[derive(Debug, Serialize, Deserialize, Shape)]
struct Paid {
    tx: String,
}

#[derive(Debug, Serialize, Deserialize, Shape)]
struct Checkout {
    order: String,
    reservation: String,
}

#[node(id = "shop/create-order@1")]
async fn create_order(input: NewOrder) -> Result<Order, NodeError> {
    let id = format!("ord-{}", input.customer);
    record(format!("create {id}"));
    Ok(Order {
        id,
        items: input.items,
        total: input.cents,
    })
}

/// A plain function: no `async`, no `Result`.
#[node(id = "risk/fraud-check@1")]
fn fraud_check(input: FraudCheck) -> Verdict {
    record(format!("fraud {}", input.order));
    Verdict { ok: true }
}

#[node(id = "stock/reserve@1")]
async fn reserve_stock(input: Reserve, ctx: &Ctx) -> Result<Held, NodeError> {
    record(format!("reserve {} run {:?}", input.order, ctx.run_id));
    Ok(Held {
        id: format!("res-{}", input.order),
    })
}

#[node(id = "stock/release@1")]
async fn release_stock(input: Release) -> Result<Verdict, NodeError> {
    record(format!("release {}", input.id));
    Ok(Verdict { ok: true })
}

#[node(id = "payments/hold@1")]
async fn hold_card(input: Hold) -> Result<Held, NodeError> {
    record(format!("hold {} {}", input.order, input.cents));
    Ok(Held {
        id: format!("hold-{}", input.order),
    })
}

#[node(id = "payments/release@1")]
async fn release_card(input: Release) -> Result<Verdict, NodeError> {
    record(format!("unhold {}", input.id));
    Ok(Verdict { ok: true })
}

#[node(id = "payments/capture@1", errors = ["card_declined"])]
async fn capture_payment(input: Capture) -> Result<Verdict, NodeError> {
    record(format!("capture {} {}", input.hold, input.tx));
    if input.tx == "bad" {
        return Err(NodeError::new(
            "card_declined",
            "The bank declined the card.",
        ));
    }
    Ok(Verdict { ok: true })
}

#[node(id = "ops/alert@1")]
async fn alert_ops(input: Alert) -> Result<Verdict, NodeError> {
    record(format!("alert {} {}", input.order, input.code));
    Ok(Verdict { ok: true })
}

/// Places an order, holds the card, waits for the payment and captures it.
#[workflow(
    http = "POST /checkout",
    auth = "required",
    errors(payment_failed = 402, card_declined = 402)
)]
async fn checkout(request: Request<CheckoutBody>, auth: Auth) -> Flow<Checkout> {
    let order = step(
        create_order,
        NewOrder {
            items: request.body.items,
            cents: request.body.cents,
            customer: auth.subject,
        },
    )
    .await?;
    if order.total > 1000 && order.id != "vip" {
        let fraud = step(fraud_check, FraudCheck { order: order.id }).await?;
    }
    let (stock, hold) = parallel!(
        step(
            reserve_stock,
            Reserve {
                order: order.id,
                items: order.items
            }
        )
        .undo(|s| step(release_stock, Release { id: s.id })),
        step(
            hold_card,
            Hold {
                order: order.id,
                cents: order.total
            }
        )
        .undo(|h| step(release_card, Release { id: h.id })),
    )
    .await?;
    let paid: Signal<Paid> = wait_for("paid").timeout("15m").await?;
    let capture = step(
        capture_payment,
        Capture {
            hold: hold.id,
            tx: paid.payload.tx,
        },
    )
    .on_error(|error| {
        step(
            alert_ops,
            Alert {
                order: order.id,
                code: error.code,
            },
        );
        fail("payment_failed")
    })
    .await?;
    Ok(Checkout {
        order: order.id,
        reservation: stock.id,
    })
}

#[test]
fn the_workflow_compiles_to_the_graph() {
    let graph = serde_json::to_value(checkout::definition().unwrap()).unwrap();
    let expected = json!({
        "name": "checkout",
        "trigger": { "http": {
            "method": "POST", "path": "/checkout",
            "auth": { "mode": "required" }, "errors": { "card_declined": 402, "payment_failed": 402 }
        } },
        "steps": [
            { "name": "order", "node": "shop/create-order@1", "inputs": {
                "cents": "${request.body.cents}", "customer": "${auth.subject}",
                "items": "${request.body.items}" } },
            { "conditions": [ { "if": "${order.total} > 1000 && ${order.id} != 'vip'", "steps": [
                { "name": "fraud", "node": "risk/fraud-check@1", "inputs": { "order": "${order.id}" } }
            ] } ] },
            { "parallel": [
                { "name": "stock", "node": "stock/reserve@1",
                  "inputs": { "items": "${order.items}", "order": "${order.id}" },
                  "undo": [ { "name": "release_stock", "node": "stock/release@1",
                              "inputs": { "id": "${stock.id}" } } ] },
                { "name": "hold", "node": "payments/hold@1",
                  "inputs": { "cents": "${order.total}", "order": "${order.id}" },
                  "undo": [ { "name": "release_card", "node": "payments/release@1",
                              "inputs": { "id": "${hold.id}" } } ] }
            ] },
            { "name": "paid", "wait": { "event": "paid", "timeout": "15m" } },
            { "name": "capture", "node": "payments/capture@1",
              "inputs": { "hold": "${hold.id}", "tx": "${paid.payload.tx}" },
              "onError": [
                { "name": "alert_ops", "node": "ops/alert@1",
                  "inputs": { "code": "${error.code}", "order": "${order.id}" } },
                { "fail": "payment_failed" }
              ] }
        ],
        "result": { "order": "${order.id}", "reservation": "${stock.id}" }
    });
    assert_eq!(graph, expected);
    assert_eq!(checkout::ID, "workflows/checkout@1");
}

fn engine() -> Engine {
    let store = Arc::new(MemoryStore::new());
    EngineBuilder::new()
        .add_node(create_order)
        .add_node(fraud_check)
        .add_node(reserve_stock)
        .add_node(release_stock)
        .add_node(hold_card)
        .add_node(release_card)
        .add_node(capture_payment)
        .add_node(alert_ops)
        .add_workflow(checkout)
        .unwrap()
        .journal(store as Arc<dyn RunJournal>)
        .build()
        .unwrap()
        .0
}

/// Starts a checkout for `customer`, which suspends at the wait, then sends it `paid`.
async fn pay(engine: &Engine, customer: &str, cents: i64, tx: &str) -> Result<Value, String> {
    let run = format!("run-{customer}");
    let options = CallOptions {
        run_id: Some(run.clone()),
        auth: Some(Principal {
            subject: customer.to_owned(),
            tenant_id: None,
            roles: Vec::new(),
            scopes: Vec::new(),
            claims: BTreeMap::new(),
        }),
        ..CallOptions::default()
    };
    let body = json!({ "body": { "items": ["book", "pen"], "cents": cents } });
    let first = engine.call_with_options(checkout::ID, body, options).await;
    assert_eq!(first.unwrap_err().code, CODE_WORKFLOW_SUSPENDED);
    let target = SignalTarget::Run(run.clone());
    engine
        .signal(&target, "paid", &json!({ "tx": tx }), None)
        .await
        .unwrap();
    engine.resume_run(&run).await.map_err(|e| e.code)
}

#[tokio::test]
async fn the_engine_runs_it_with_the_nodes_in_process() {
    let out = pay(&engine(), "ana", 1500, "tx-1").await.unwrap();
    assert_eq!(
        out,
        json!({ "order": "ord-ana", "reservation": "res-ord-ana" })
    );
    let log = log_of("ord-ana");
    assert_eq!(log[0], "create ord-ana");
    assert_eq!(log[1], "fraud ord-ana", "1500 is over 1000");
    assert!(log.contains(&"reserve ord-ana run Some(\"run-ana\")".to_owned()));
    assert!(log.contains(&"hold ord-ana 1500".to_owned()));
    assert_eq!(log.last().unwrap(), "capture hold-ord-ana tx-1");
}

#[tokio::test]
async fn a_failed_capture_alerts_and_undoes_the_holds() {
    let err = pay(&engine(), "bia", 10, "bad").await.unwrap_err();
    assert_eq!(err, "payment_failed");
    let log = log_of("ord-bia");
    assert!(
        !log.iter().any(|l| l.starts_with("fraud")),
        "10 is not over 1000"
    );
    assert!(log.contains(&"alert ord-bia card_declined".to_owned()));
    assert!(log.contains(&"release res-ord-bia".to_owned()));
    assert!(log.contains(&"unhold hold-ord-bia".to_owned()));
}
