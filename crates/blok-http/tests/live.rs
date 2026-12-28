//! Live routes (BLOK-269, ADR 0064) against a hub and a node the test drives, on a paused clock.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use blok_domain::{BlokError, NodeContract, Principal};
use blok_engine::{Engine, EngineBuilder, FixedClock, NodeContext, NodeHandler};
use blok_http::live::{Heard, Listener, LiveHost, LiveSlot, parse_events};
use blok_http::{AnswerOptions, Authenticator, HttpAnswer, HttpBinding, HttpRequest, answer};
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio::time::Instant;

/// Says what it was asked to listen to, and speaks when the test does.
struct Hub {
    asked: Mutex<Vec<String>>,
    says: watch::Sender<Option<Heard>>,
}

struct Ear(watch::Receiver<Option<Heard>>);

impl LiveHost for Hub {
    fn listen(&self, channels: &[String]) -> Box<dyn Listener> {
        self.asked.lock().unwrap().extend_from_slice(channels);
        Box::new(Ear(self.says.subscribe()))
    }
}

#[async_trait]
impl Listener for Ear {
    async fn next(&mut self) -> Heard {
        self.0.changed().await.unwrap();
        self.0.borrow_and_update().unwrap()
    }
}

/// Answers each look with the next of `answers`, then with `{}`, and keeps what it was given.
struct Look {
    contract: NodeContract,
    answers: Mutex<VecDeque<Result<Value, &'static str>>>,
    seen: Arc<Mutex<Vec<Value>>>,
}

#[async_trait]
impl NodeHandler for Look {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        self.seen.lock().unwrap().push(input);
        let next = self.answers.lock().unwrap().pop_front();
        match next.unwrap_or_else(|| Ok(json!({ "events": [], "empty": true }))) {
            Ok(found) => Ok(found),
            Err(code) => Err(ctx.fail(code, "said the test")),
        }
    }
}

#[derive(Default)]
struct SignsIn {
    signed_out: AtomicBool,
}

#[async_trait]
impl Authenticator for SignsIn {
    async fn authenticate(&self, _: &HttpRequest) -> Option<Principal> {
        serde_json::from_value(json!({ "subject": "ana", "claims": { "exp": 1_010 } })).ok()
    }

    async fn revoked(&self, _: &Principal) -> bool {
        self.signed_out.load(Ordering::Relaxed)
    }
}

struct Bench {
    binding: HttpBinding,
    engine: Arc<Engine>,
    options: AnswerOptions,
    hub: Arc<Hub>,
    door: Arc<SignsIn>,
    seen: Arc<Mutex<Vec<Value>>>,
}

fn bench(live: &Value, more: Value, answers: Vec<Result<Value, &'static str>>) -> Bench {
    let id = "workflows/runs/watch@1";
    let mut workflow = json!({
        "name": "runs/watch",
        "trigger": { "http": { "method": "GET", "path": "/runs/:id", "live": live,
            "auth": { "mode": "required" }, "errors": { "gone": 410, "busy": 503 } } },
        "steps": [{ "name": "found", "node": "test/look@1", "inputs": { "live": "${request.live}" } }],
        "result": "${found}"
    });
    if let (Value::Object(wf), Value::Object(more)) = (&mut workflow, more) {
        wf.extend(more);
    }
    let workflow = serde_json::from_value(workflow).unwrap();
    let contract = json!({
        "id": "test/look@1", "input": { "type": "object" }, "output": { "type": "object" },
        "errors": ["gone", "busy"], "retryable": ["busy"], "retries": 0
    });
    let seen = Arc::default();
    let look = Look {
        contract: serde_json::from_value(contract).unwrap(),
        answers: Mutex::new(answers.into()),
        seen: Arc::clone(&seen),
    };
    let binding = blok_http::http_binding(id, &workflow, &BTreeMap::new());
    let (engine, _) = EngineBuilder::new()
        .node(Arc::new(look))
        .workflow(id, workflow)
        .build()
        .unwrap();
    let hub = Arc::new(Hub {
        asked: Mutex::default(),
        says: watch::Sender::new(None),
    });
    let door = Arc::new(SignsIn::default());
    let options = AnswerOptions {
        live: Some(LiveSlot::new(Arc::clone(&hub) as Arc<dyn LiveHost>)),
        authenticate: Some(Arc::clone(&door) as Arc<dyn Authenticator>),
        clock: Arc::new(FixedClock::new(0)),
        ..AnswerOptions::default()
    };
    Bench {
        binding: binding.unwrap().unwrap(),
        engine: engine.into(),
        options,
        hub,
        door,
        seen,
    }
}

impl Bench {
    async fn ask(&self, request: &HttpRequest) -> HttpAnswer {
        answer(&self.binding, &self.engine, request, &self.options).await
    }

    async fn read(&self, request: &HttpRequest) -> String {
        self.read_all(request).await.0
    }

    /// The whole stream as text, read to its end, and whether its connection is then cut.
    async fn read_all(&self, request: &HttpRequest) -> (String, bool) {
        let ans = self.ask(request).await;
        assert_eq!(ans.status, 200, "{}", ans.body);
        let mut all = ans.raw_body.unwrap();
        let mut stream = self.options.live.as_ref().unwrap().take().unwrap();
        while let Some(bytes) = stream
            .next(&self.binding, &self.engine, &self.options)
            .await
        {
            assert_ne!(bytes, [0_u8; 0]);
            all.extend(bytes);
        }
        (String::from_utf8(all).unwrap(), stream.cut())
    }

    fn cursors(&self) -> Vec<Value> {
        let seen = self.seen.lock().unwrap();
        seen.iter().map(|i| i["live"]["cursor"].clone()).collect()
    }
}

fn get() -> HttpRequest {
    HttpRequest {
        method: "GET".to_owned(),
        params: json!({ "id": "7" }),
        query: json!({ "after": "4" }),
        ..HttpRequest::default()
    }
}

fn on(more: Value) -> Value {
    let mut live = json!({ "on": ["run:${request.params.id}", "user:${auth.subject}"] });
    if let (Value::Object(live), Value::Object(more)) = (&mut live, more) {
        live.extend(more);
    }
    live
}

#[tokio::test(start_paused = true)]
async fn a_stream_looks_on_while_its_cursor_moves_and_ends_when_done() {
    let bench = bench(
        &on(json!({ "cursor": "${request.query.after}" })),
        json!({}),
        vec![
            Ok(json!({ "events": [{ "id": 5, "data": "a" }] })),
            Ok(json!({ "events": [{ "data": "b" }], "cursor": "9" })),
            Ok(json!({ "events": [] })),
            Ok(json!({ "events": [{ "data": { "end": true } }], "done": true })),
        ],
    );
    let start = Instant::now();
    let text = bench.read(&get()).await;
    let ids = [json!("5"), json!("9"), Value::Null];
    let events = parse_events(&text);
    let got: Vec<Value> = events.iter().map(|e| e["id"].clone()).collect();
    assert_eq!(got, ids, "{text}");
    assert_eq!(events[2]["data"], json!({ "end": true }));
    assert_eq!(bench.cursors(), ["4", "5", "9", "9"]);
    assert_eq!(*bench.hub.asked.lock().unwrap(), ["run:7", "user:ana"]);
    // The fourth look came from the clock, after `every`.
    let took = start.elapsed();
    assert!(took >= Duration::from_secs(15), "{took:?}");
    assert!(took < Duration::from_secs(16), "{took:?}");
}

#[tokio::test(start_paused = true)]
async fn the_same_events_again_wait_for_their_channel() {
    // A state, not a log: it has events at every look and a cursor that does not move.
    let state = || Ok(json!({ "events": [{ "data": "on" }], "cursor": "v1" }));
    let bench = bench(
        &on(json!({ "every": "10s", "timeout": "25s" })),
        json!({}),
        (0..50).map(|_| state()).collect(),
    );
    bench.read(&get()).await;
    // At 0 and, the cursor moved from none, at once again; then at 10 s and 20 s.
    assert_eq!(bench.cursors().len(), 4);
}

#[tokio::test(start_paused = true)]
async fn a_quiet_stream_says_so_and_ends_with_its_time_or_its_token() {
    let mut bench = bench(
        &on(json!({ "every": "1h", "timeout": "40s" })),
        json!({}),
        vec![],
    );
    let start = Instant::now();
    assert_eq!(bench.read(&get()).await, ": waiting\n\n: waiting\n\n");
    assert_eq!(start.elapsed(), Duration::from_secs(40));
    // The token stops at second 1010, ten seconds from now.
    bench.options.clock = Arc::new(FixedClock::new(1_000_000));
    let start = Instant::now();
    assert_eq!(bench.read(&get()).await, "");
    assert_eq!(start.elapsed(), Duration::from_secs(10));
}

#[tokio::test(start_paused = true)]
async fn a_stream_ends_when_it_was_silent_as_long_as_its_client_asked() {
    let found = |events: Value| Ok(json!({ "events": events, "idleSeconds": 7 }));
    let bench = bench(
        &on(json!({ "every": "5s", "cutUnlessDone": true })),
        json!({}),
        vec![
            found(json!([])),
            found(json!([{ "id": "1", "data": "a" }])),
            found(json!([])),
            found(json!([])),
            found(json!([])),
        ],
    );
    let start = Instant::now();
    let (text, cut) = bench.read_all(&get()).await;
    assert_eq!(parse_events(&text).len(), 1);
    // The event came at 5 s and starts the time again. The workflow asked for this end: it is clean.
    assert_eq!(start.elapsed().as_secs(), 12);
    assert!(!cut);
}

#[tokio::test(start_paused = true)]
async fn the_first_look_may_refuse_in_its_own_words_or_set_the_streams_headers() {
    let refusal = json!({ "$http": {
        "status": 400, "headers": { "content-type": "text/plain" },
        "body": "Timeout seconds must be less than 600"
    } });
    let refused = bench(&on(json!({})), json!({}), vec![Ok(refusal)]);
    let ans = refused.ask(&get()).await;
    assert_eq!(ans.status, 400);
    assert_eq!(ans.body, "Timeout seconds must be less than 600");
    let kind = ("content-type".to_owned(), "text/plain".to_owned());
    assert!(ans.headers.contains(&kind), "{:?}", ans.headers);
    assert!(refused.options.live.as_ref().unwrap().take().is_none());

    let found = json!({ "$http": {
        "status": 200, "headers": { "x-stream-version": "v2" },
        "body": { "events": [{ "id": "1", "data": "a" }] }
    } });
    let streams = bench(&on(json!({})), json!({}), vec![Ok(found)]);
    let ans = streams.ask(&get()).await;
    let version = ("x-stream-version".to_owned(), "v2".to_owned());
    assert!(ans.headers.contains(&version), "{:?}", ans.headers);
    assert_eq!(ans.raw_body.unwrap(), b"id: 1\ndata: a\n\n");
}

#[tokio::test(start_paused = true)]
async fn an_error_is_an_answer_first_and_an_event_later() {
    let first = bench(&on(json!({})), json!({}), vec![Err("gone")]);
    let ans = first.ask(&get()).await;
    assert_eq!(
        (ans.status, ans.body["error"].as_str()),
        (410, Some("gone"))
    );
    assert!(first.options.live.as_ref().unwrap().take().is_none());

    let some = || Ok(json!({ "events": [{ "id": "1", "data": 1 }] }));
    let later = bench(&on(json!({})), json!({}), vec![some(), Err("gone")]);
    let events = parse_events(&later.read(&get()).await);
    assert_eq!(events[1]["event"], "error");
    assert_eq!(events[1]["data"]["error"], "gone");
    // One that passes ends the stream: the client comes back from its cursor.
    let passing = bench(&on(json!({})), json!({}), vec![some(), Err("busy")]);
    assert_eq!(parse_events(&passing.read(&get()).await).len(), 1);

    let wrong = bench(&on(json!({})), json!({}), vec![Ok(json!({ "rows": [] }))]);
    assert_eq!(wrong.ask(&get()).await.status, 500);
}

#[tokio::test(start_paused = true)]
async fn ndjson_sends_the_data_alone() {
    let found =
        json!({ "events": [{ "id": "1", "data": "a" }, { "data": { "n": 2 } }], "done": true });
    let bench = bench(&on(json!({ "as": "ndjson" })), json!({}), vec![Ok(found)]);
    assert_eq!(bench.read(&get()).await, "\"a\"\n{\"n\":2}\n");
}

fn poll(answers: Vec<Result<Value, &'static str>>) -> Bench {
    let response = json!({
        "wait": "${found.empty} == true", "status": "${found.status}",
        "headers": { "x-handle": "${found.handle}" }
    });
    let live = on(json!({ "as": "answer", "every": "10s", "timeout": "25s" }));
    bench(&live, json!({ "response": response }), answers)
}

#[tokio::test(start_paused = true)]
async fn a_long_poll_answers_the_look_that_found_something() {
    let nothing = || Ok(json!({ "empty": true }));
    let found = json!({ "empty": false, "status": 409, "handle": "h2" });
    let bench = poll(vec![nothing(), nothing(), Ok(found)]);
    let speak = async {
        tokio::time::sleep(Duration::from_secs(3)).await;
        bench.hub.says.send_replace(Some(Heard::Changed));
        tokio::time::sleep(Duration::from_secs(1)).await;
        bench.hub.says.send_replace(Some(Heard::Changed));
    };
    let start = Instant::now();
    let request = get();
    let (ans, ()) = tokio::join!(bench.ask(&request), speak);
    assert_eq!(start.elapsed(), Duration::from_secs(4));
    assert_eq!(ans.status, 409);
    assert!(
        ans.headers
            .contains(&("x-handle".to_owned(), "h2".to_owned()))
    );
}

#[tokio::test(start_paused = true)]
async fn a_long_poll_answers_at_the_end_of_its_time_and_when_the_server_stops() {
    let bench = poll(vec![]);
    let start = Instant::now();
    assert_eq!(bench.ask(&get()).await.status, 200);
    assert_eq!(start.elapsed(), Duration::from_secs(25));
    let last = |bench: &Bench| -> Vec<Value> {
        let seen = bench.seen.lock().unwrap();
        seen.iter().map(|i| i["live"]["last"].clone()).collect()
    };
    // At 0, 10 and 20 seconds, and the last at 25.
    assert_eq!(last(&bench), [false, false, false, true]);

    let bench = poll(vec![]);
    let start = Instant::now();
    let request = get();
    let stop = async {
        tokio::time::sleep(Duration::from_secs(2)).await;
        bench.hub.says.send_replace(Some(Heard::Closing));
    };
    let (ans, ()) = tokio::join!(bench.ask(&request), stop);
    assert_eq!((ans.status, start.elapsed()), (200, Duration::from_secs(2)));
    assert_eq!(last(&bench), [false, true]);
}

#[tokio::test(start_paused = true)]
async fn a_revoked_token_sees_nothing_that_changes_after() {
    let secret = || Ok(json!({ "events": [{ "data": "secret" }], "empty": false }));
    let quiet = || Ok(json!({ "events": [], "empty": true }));
    let request = get();
    let stream = bench(&on(json!({})), json!({}), vec![quiet(), secret()]);
    let long_poll = poll(vec![quiet(), secret()]);
    for bench in [&stream, &long_poll] {
        let sign_out = async {
            tokio::time::sleep(Duration::from_secs(3)).await;
            bench.door.signed_out.store(true, Ordering::Relaxed);
            bench.hub.says.send_replace(Some(Heard::Changed));
        };
        if std::ptr::eq(bench, &raw const stream) {
            let (text, ()) = tokio::join!(bench.read(&request), sign_out);
            assert_eq!(text, "");
        } else {
            let (ans, ()) = tokio::join!(bench.ask(&request), sign_out);
            assert_eq!(
                (ans.status, &ans.body["error"]),
                (401, &json!("unauthenticated"))
            );
        }
        assert_eq!(bench.cursors().len(), 1, "it never looked again");
    }
}

#[tokio::test(start_paused = true)]
async fn a_busy_channel_makes_at_most_twenty_looks_a_second() {
    let bench = bench(&on(json!({ "timeout": "2s" })), json!({}), vec![]);
    let request = get();
    let busy = async {
        for _ in 0..1_900 {
            bench.hub.says.send_replace(Some(Heard::Changed));
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    };
    tokio::join!(bench.read(&request), busy);
    let looks = bench.cursors().len();
    assert!((30..=41).contains(&looks), "{looks}");
}

#[tokio::test]
async fn with_no_hub_a_route_answers_what_is_there() {
    let mut stream = bench(
        &on(json!({})),
        json!({}),
        vec![Ok(json!({ "events": [{ "id": "1", "data": 1 }] }))],
    );
    stream.options.live = None;
    let ans = stream.ask(&get()).await;
    assert_eq!(ans.raw_body.unwrap(), b"id: 1\ndata: 1\n\n");
    let mut held = poll(vec![]);
    held.options.live = None;
    assert_eq!(held.ask(&get()).await.status, 200);
}

#[tokio::test(start_paused = true)]
async fn only_done_closes_a_stream_that_is_cut_otherwise() {
    let end = |done| Ok(json!({ "events": [{ "data": 1 }], "done": done }));
    for (more, answers, cut) in [
        (json!({ "cutUnlessDone": true }), vec![end(true)], false),
        (json!({ "cutUnlessDone": true }), vec![end(false)], true),
        (
            json!({ "cutUnlessDone": true }),
            vec![end(false), Err("busy")],
            true,
        ),
        (
            json!({ "cutUnlessDone": true }),
            vec![end(false), Err("gone")],
            true,
        ),
        (json!({}), vec![end(false)], false),
    ] {
        let bench = bench(&on(more), json!({}), answers);
        assert_eq!(bench.read_all(&get()).await.1, cut);
    }
}

#[tokio::test(start_paused = true)]
async fn a_channel_named_by_the_access_rule_is_heard_before_the_first_look() {
    let ruled = || {
        json!({ "steps": [
            { "name": "access", "node": "test/look@1", "inputs": { "who": "${auth.subject}" } },
            { "name": "found", "node": "test/look@1", "inputs": { "live": "${request.live}" } }
        ] })
    };
    let live = json!({ "on": ["env:${access.env.id}"], "cursor": "${access.env.seen}" });
    let env = || Ok(json!({ "env": { "id": "e1", "seen": 7 } }));
    let last = || Ok(json!({ "events": [{ "data": "a" }], "done": true }));
    let open = bench(&live, ruled(), vec![env(), env(), last()]);
    assert_eq!(open.read(&get()).await, "data: a\n\n");
    assert_eq!(*open.hub.asked.lock().unwrap(), ["env:e1"]);
    let seen = open.seen.lock().unwrap().clone();
    assert_eq!(seen[0], json!({ "who": "ana" }));
    assert_eq!(seen[2]["live"]["cursor"], "7");
    // A caller the rule refuses hears nothing, and gets the rule's own error.
    let shut = bench(&live, ruled(), vec![Err("gone")]);
    assert_eq!(shut.ask(&get()).await.status, 410);
    assert!(shut.hub.asked.lock().unwrap().is_empty());
}

/// BLOK-718: `allow` is asked before the channels are named, so a rule that found nobody refuses
/// instead of failing on what it did not find.
#[tokio::test(start_paused = true)]
async fn a_caller_the_rule_does_not_allow_is_refused_before_its_channels_are_named() {
    let ruled = json!({ "steps": [
        { "name": "access", "node": "test/look@1", "inputs": { "who": "${auth.subject}" } },
        { "fail": "gone", "if": "!(${access.rows.0.id} != null)" },
        { "name": "found", "node": "test/look@1", "inputs": { "live": "${request.live}" } }
    ] });
    let live = json!({ "on": ["store:${access.rows.0.id}"] });
    let shut = bench(&live, ruled.clone(), vec![Ok(json!({ "rows": [] }))]);
    assert_eq!(shut.ask(&get()).await.status, 410);
    assert!(shut.hub.asked.lock().unwrap().is_empty());
    let mine = || Ok(json!({ "rows": [{ "id": "s1" }] }));
    let last = Ok(json!({ "events": [], "done": true }));
    let open = bench(&live, ruled, vec![mine(), mine(), last]);
    assert_eq!(open.ask(&get()).await.status, 200);
    assert_eq!(*open.hub.asked.lock().unwrap(), ["store:s1"]);
}
