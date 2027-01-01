//! Finding runs (BLOK-422, BLOK-423, BLOK-435): every store answers as this file's own reading of
//! the runs it saved, page by page and in numbers.

use std::collections::BTreeMap;

use blok_domain::{Span, UnitKind};
use blok_engine::{
    KeptWhy, RetryOf, RunCursor, RunFacts, RunJournal, RunLease, RunRecord, RunSearch, RunState,
    RunStatus, TraceRun, TraceSpan, TraceStore,
};
use serde_json::json;

/// Far from what the other suites save, so a search by time finds only these.
const START: u64 = 9_000_000_000_000;
const NOW: u64 = START + 1_000_000;

/// A run as the test knows it, apart from any store.
#[derive(Clone)]
struct Known {
    id: String,
    workflow: String,
    at: u64,
    state: RunState,
    durable: bool,
    took: u64,
    code: Option<&'static str>,
    by: &'static str,
    subject: Option<String>,
    parent: Option<String>,
    retry_of: Option<String>,
    tags: BTreeMap<String, String>,
}

fn known(n: u64) -> Known {
    let durable = !n.is_multiple_of(5);
    let plain = [RunState::Completed, RunState::Failed, RunState::Cancelled];
    let state = if durable {
        RunState::ALL[usize::try_from(n / 5 + n).unwrap() % RunState::ALL.len()]
    } else {
        plain[usize::try_from(n / 5).unwrap() % plain.len()]
    };
    let code = match state {
        RunState::Failed | RunState::Compensated | RunState::Stuck if n.is_multiple_of(2) => {
            Some("card_declined")
        }
        RunState::Failed | RunState::Compensated | RunState::Stuck | RunState::Retrying => {
            Some("upstream_unavailable")
        }
        RunState::Cancelled if !durable => Some("run_cancelled"),
        _ => None,
    };
    let mut tags = BTreeMap::from([("order".to_owned(), format!("ord-{}", n % 40))]);
    if n.is_multiple_of(3) {
        tags.insert("shop".to_owned(), "são paulo".to_owned());
    }
    Known {
        id: format!("find_{:03}", (n * 37) % 200),
        workflow: format!(
            "workflows/find/{}@1",
            if n.is_multiple_of(4) { "a" } else { "b" }
        ),
        // Ten of each millisecond, so a page ends in the middle of one.
        at: START + n / 10,
        state,
        durable,
        took: (n % 7) * 100,
        code,
        by: ["http", "cron", "rerun"][usize::try_from(n % 3).unwrap()],
        subject: n.is_multiple_of(6).then(|| "ana".to_owned()),
        parent: (durable && n % 11 == 1).then(|| "find_parent".to_owned()),
        retry_of: (durable && n % 13 == 2).then(|| "find_first".to_owned()),
        tags,
    }
}

impl Known {
    fn facts(&self) -> RunFacts {
        RunFacts {
            started_by: Some(self.by.to_owned()),
            subject: self.subject.clone(),
            tags: self.tags.clone(),
            ..RunFacts::default()
        }
    }

    fn record(&self) -> RunRecord {
        let status = match self.state {
            RunState::Retrying => RunStatus::Running,
            other => RunStatus::parse_str(other.as_str()).unwrap(),
        };
        let held = self.state == RunState::Running;
        RunRecord {
            run_id: self.id.clone(),
            workflow_id: self.workflow.clone(),
            plan_hash: None,
            status,
            input: json!({ "secret": "kept for the resume" }),
            auth: None,
            output: None,
            error: self.code.map(|code| format!("[{code}] (pay@1): No.")),
            wakeup_step_key: (self.state == RunState::Waiting).then(|| "approval".to_owned()),
            wakeup_at_ms: None,
            run_key: None,
            parent_run_id: self.parent.clone(),
            abandoned: None,
            retry_of: self
                .retry_of
                .clone()
                .map(|run_id| RetryOf { run_id, by: None }),
            cancel: None,
            created_at_ms: self.at,
            updated_at_ms: self.at + self.took,
            lease: RunLease {
                owner: held.then(|| "w1".to_owned()),
                generation: 1,
                attempt: 1,
                lease_until_ms: held.then_some(NOW),
                next_at_ms: None,
            },
            facts: self.facts(),
            waited_ms: 0,
        }
    }

    fn trace(&self) -> TraceRun {
        // The trace of a run that waits is of an execution that ended without an answer.
        let suspended = self.durable.then_some("workflow_suspended");
        #[allow(clippy::cast_precision_loss)]
        TraceRun {
            run_id: self.id.clone(),
            workflow_id: self.workflow.clone(),
            ok: self.state == RunState::Completed,
            error_code: match self.state {
                RunState::Completed => None,
                _ => self.code.or(suspended).map(str::to_owned),
            },
            duration_ms: self.took as f64,
            started_at_ms: self.at,
            trace_id: Some(format!("trace-{}", self.id)),
            parent_span_id: None,
            facts: self.facts(),
        }
    }

    fn found(&self, search: &RunSearch) -> bool {
        let took = if self.state.has_ended() {
            self.took
        } else {
            NOW - self.at
        };
        let same = |wanted: &Option<String>, has: Option<&str>| {
            wanted.is_none() || wanted.as_deref() == has
        };
        same(&search.workflow_id, Some(&self.workflow))
            && (search.states.is_empty() || search.states.contains(&self.state))
            && self.at >= search.since_ms.unwrap_or(0)
            && self.at < search.until_ms.unwrap_or(u64::MAX)
            && took >= search.min_ms.unwrap_or(0)
            && same(&search.started_by, Some(self.by))
            && search.not_started_by.as_deref() != Some(self.by)
            && same(&search.subject, self.subject.as_deref())
            && same(&search.parent_run_id, self.parent.as_deref())
            && same(&search.retry_of, self.retry_of.as_deref())
            && same(&search.error_code, self.code)
            && search
                .tags
                .iter()
                .all(|(name, value)| self.tags.get(name) == Some(value))
            && (search.run_ids.is_empty() || search.run_ids.contains(&self.id))
            && search.text.as_ref().is_none_or(|text| {
                *text == self.id || self.tags.values().any(|value| value == text)
            })
    }
}

fn searches() -> Vec<RunSearch> {
    let base = RunSearch {
        since_ms: Some(START),
        now_ms: NOW,
        limit: 7,
        ..RunSearch::default()
    };
    let text = |text: &str| Some(text.to_owned());
    let tag = |name: &str, value: &str| (name.to_owned(), value.to_owned());
    let mut all = vec![base.clone()];
    let mut add = |change: &dyn Fn(&mut RunSearch)| {
        for workflow in [None, text("workflows/find/a@1")] {
            let mut search = base.clone();
            search.workflow_id = workflow;
            change(&mut search);
            all.push(search);
        }
    };
    for state in RunState::ALL {
        add(&|s| s.states = vec![state]);
    }
    add(&|s| s.states = vec![RunState::Failed, RunState::Compensated, RunState::Waiting]);
    add(&|s| s.states = vec![RunState::Completed, RunState::Running]);
    add(&|s| s.since_ms = Some(START + 5));
    add(&|s| s.until_ms = Some(START + 9));
    add(&|s| s.min_ms = Some(300));
    add(&|s| (s.min_ms, s.states) = (Some(300), vec![RunState::Completed]));
    add(&|s| s.started_by = text("cron"));
    add(&|s| s.not_started_by = text("cron"));
    add(&|s| s.subject = text("ana"));
    add(&|s| s.parent_run_id = text("find_parent"));
    add(&|s| s.retry_of = text("find_first"));
    add(&|s| s.error_code = text("card_declined"));
    add(&|s| s.error_code = text("card_decl%"));
    add(&|s| s.tags = [tag("order", "ord-7")].into());
    add(&|s| s.tags = [tag("order", "ord-6"), tag("shop", "são paulo")].into());
    add(&|s| s.tags = [tag("order", "nobody")].into());
    add(&|s| (s.tags, s.states) = ([tag("shop", "são paulo")].into(), vec![RunState::Failed]));
    add(&|s| s.text = text("ord-9"));
    add(&|s| s.text = text("find_037"));
    add(&|s| s.text = text("%"));
    add(&|s| {
        s.run_ids = vec![
            "find_037".to_owned(),
            "find_074".to_owned(),
            "gone".to_owned(),
        ];
    });
    all
}

/// Saves the runs, then holds the store to what this file says of them. A store of its own: the
/// open runs it leaves would be claimed by the engines of other suites.
pub async fn assert_run_search_conformance<S: RunJournal + TraceStore>(store: &S) {
    let mut all: Vec<Known> = (0..200).map(known).collect();
    for run in &all {
        if run.durable {
            store.start_run(&run.record()).await.unwrap();
        }
        // Half of the journaled ones have no history yet.
        if !run.durable || run.at.is_multiple_of(2) {
            store.save_whole_run(run.trace(), Vec::new()).await.unwrap();
        }
    }
    // Somebody trying a workflow out: on no page, in no count, and with no number.
    let tried = Known {
        id: "try_find".to_owned(),
        durable: false,
        ..known(0)
    };
    store
        .save_whole_run(tried.trace(), Vec::new())
        .await
        .unwrap();
    store.flush().await.unwrap();
    all.sort_by(|a, b| {
        use std::cmp::Reverse;
        let order = |run: &Known| (Reverse(run.at), !run.durable, Reverse(run.id.clone()));
        order(a).cmp(&order(b))
    });
    for search in searches() {
        assert_pages(store, &all, &search).await;
    }
    assert_a_new_run_moves_no_page(store, &all).await;
    assert_rows_say_what_is_known(store, &all).await;
    assert_paths(store).await;
    assert_deletes(store).await;
}

async fn assert_pages<S: TraceStore>(store: &S, all: &[Known], search: &RunSearch) {
    let expected: Vec<&Known> = all.iter().filter(|run| run.found(search)).collect();
    let mut ids = Vec::new();
    let mut asked = search.clone();
    loop {
        let page = store.search_runs(&asked).await.unwrap();
        assert!(page.runs.len() <= 7, "{search:?}");
        ids.extend(page.runs.iter().map(|run| run.id.clone()));
        let Some(next) = page.next else { break };
        assert_eq!(
            page.runs.len(),
            7,
            "a page with a next one is full: {search:?}"
        );
        // As a caller sends it back.
        asked.after = Some(RunCursor::parse(&next.to_string()).unwrap());
    }
    let wanted: Vec<&String> = expected.iter().map(|run| &run.id).collect();
    assert_eq!(ids.iter().collect::<Vec<_>>(), wanted, "{search:?}");
    let mut counts: BTreeMap<RunState, u64> = BTreeMap::new();
    for run in &expected {
        *counts.entry(run.state).or_default() += 1;
    }
    assert_eq!(
        store.count_runs(search).await.unwrap(),
        counts,
        "{search:?}"
    );
}

/// A run that starts between two pages is on neither, and repeats no other.
async fn assert_a_new_run_moves_no_page<S: RunJournal + TraceStore>(store: &S, all: &[Known]) {
    let mut search = RunSearch {
        since_ms: Some(START),
        until_ms: Some(START + 100),
        limit: 15,
        now_ms: NOW,
        ..RunSearch::default()
    };
    let first = store.search_runs(&search).await.unwrap();
    let new = Known {
        id: "find_new".to_owned(),
        at: START + 50,
        ..known(1)
    };
    store.start_run(&new.record()).await.unwrap();
    search.after = first.next;
    let second = store.search_runs(&search).await.unwrap();
    let ids = first.runs.iter().chain(&second.runs).map(|run| &run.id);
    assert!(ids.eq(all.iter().take(30).map(|run| &run.id)));
    store
        .delete_runs(&["find_new".to_owned()], NOW)
        .await
        .unwrap();
}

async fn assert_rows_say_what_is_known<S: TraceStore>(store: &S, all: &[Known]) {
    let ids = all.iter().map(|run| run.id.clone()).collect();
    let search = RunSearch {
        run_ids: ids,
        limit: 200,
        now_ms: NOW,
        ..RunSearch::default()
    };
    let rows = store.search_runs(&search).await.unwrap().runs;
    assert_eq!(rows.len(), all.len());
    let mut numbers: BTreeMap<&str, Vec<u64>> = BTreeMap::new();
    for (row, run) in rows.iter().zip(all) {
        assert_eq!((&row.id, &row.workflow), (&run.id, &run.workflow));
        assert_eq!((row.status, row.durable), (run.state, run.durable));
        assert_eq!(row.error_code.as_deref(), run.code, "{}", run.id);
        assert_eq!(row.facts, run.facts());
        assert_eq!(row.started_at_ms, run.at);
        let ended = run.state.has_ended();
        assert_eq!(row.ended_at_ms, ended.then_some(run.at + run.took));
        assert_eq!(row.duration_ms.is_some(), ended);
        let waits = run.state == RunState::Waiting;
        assert_eq!(row.waiting_at.is_some(), waits);
        // Every run whose execution was recorded has a number of its workflow, and only one.
        let recorded = !run.durable || run.at.is_multiple_of(2);
        assert_eq!(row.number.is_some(), recorded, "{}", run.id);
        numbers.entry(&run.workflow).or_default().extend(row.number);
    }
    for (workflow, mut of) in numbers {
        of.sort_unstable();
        let last = of.len() as u64;
        assert_eq!(of, (1..=last).collect::<Vec<_>>(), "{workflow}");
    }
    let numbered = rows.iter().find(|row| row.number == Some(3)).unwrap();
    let by_number = RunSearch {
        run_ids: Vec::new(),
        workflow_id: Some(numbered.workflow.clone()),
        text: Some("#3".to_owned()),
        ..search
    };
    let found = store.search_runs(&by_number).await.unwrap().runs;
    assert_eq!(
        found.iter().map(|row| &row.id).collect::<Vec<_>>(),
        [&numbered.id]
    );
}

/// A finished run's path comes from its spans; an open one's also from its journal.
async fn assert_paths<S: RunJournal + TraceStore>(store: &S) {
    let run = Known {
        id: "find_path".to_owned(),
        durable: true,
        state: RunState::Waiting,
        ..known(1)
    };
    store.start_run(&run.record()).await.unwrap();
    let span = |path: &str, error: Option<&str>, within: Option<&str>| TraceSpan {
        values: None,
        run_id: run.id.clone(),
        span: Span {
            id: "a/b@1".to_owned(),
            kind: UnitKind::Node,
            parent: None,
            key: None,
            ms: 1.0,
            attempts: 1,
            ok: error.is_none(),
            error: error.map(str::to_owned),
            path: Some(path.to_owned()),
            within: within.map(str::to_owned),
            branch: None,
        },
        recorded_at_ms: run.at,
    };
    let spans = vec![
        span("load", None, None),
        span("each[0]", Some("refused"), None),
        span("each[1]", None, None),
        span("inner", None, Some("load")),
    ];
    store.save_whole_run(run.trace(), spans).await.unwrap();
    store.flush().await.unwrap();
    let search = RunSearch {
        run_ids: vec![run.id.clone()],
        limit: 1,
        now_ms: NOW,
        ..RunSearch::default()
    };
    let rows = store.search_runs(&search).await.unwrap().runs;
    let paths = store.run_paths(&rows).await.unwrap();
    let path: Vec<(&str, &str)> = paths[&run.id]
        .iter()
        .map(|step| (step.path.as_str(), step.state))
        .collect();
    assert_eq!(
        path,
        [
            ("load", "succeeded"),
            ("each", "failed"),
            ("approval", "waiting")
        ]
    );
}

/// A run goes with all that was kept of it; an open one, one a parent still reads and one that
/// answers a caller's key stay, and say why.
async fn assert_deletes<S: RunJournal + TraceStore>(store: &S) {
    let run = |id: &str, state: RunState| Known {
        id: id.to_owned(),
        workflow: "workflows/find/gone@1".to_owned(),
        state,
        durable: true,
        parent: None,
        retry_of: None,
        ..known(1)
    };
    let done = run("gone_done", RunState::Completed);
    let open = run("gone_open", RunState::Waiting);
    let child = Known {
        parent: Some(open.id.clone()),
        ..run("gone_child", RunState::Completed)
    };
    let plain = Known {
        durable: false,
        ..run("gone_plain", RunState::Completed)
    };
    let keyed = run("gone_keyed", RunState::Completed);
    for known in [&done, &open, &child] {
        store.start_run(&known.record()).await.unwrap();
        store
            .save_whole_run(known.trace(), Vec::new())
            .await
            .unwrap();
    }
    let answers = RunRecord {
        run_key: Some("http:idem-1".to_owned()),
        updated_at_ms: NOW,
        ..keyed.record()
    };
    store.start_run(&answers).await.unwrap();
    store
        .save_whole_run(plain.trace(), Vec::new())
        .await
        .unwrap();
    store.flush().await.unwrap();
    let ids = [
        "gone_done",
        "gone_open",
        "gone_child",
        "gone_plain",
        "gone_keyed",
        "gone_never",
    ];
    let ids = ids.map(str::to_owned);
    let mut gone = store.delete_runs(&ids, NOW).await.unwrap();
    gone.deleted.sort();
    gone.kept.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(gone.deleted, ["gone_done", "gone_plain"]);
    let kept: Vec<(&str, KeptWhy)> = gone
        .kept
        .iter()
        .map(|(id, why)| (id.as_str(), *why))
        .collect();
    let expected = [
        ("gone_child", KeptWhy::ParentOpen),
        ("gone_keyed", KeptWhy::AnswersAKey),
        ("gone_never", KeptWhy::NotFound),
        ("gone_open", KeptWhy::NotEnded),
    ];
    assert_eq!(kept, expected);
    assert!(store.get_run("gone_done").await.unwrap().is_none());
    assert_eq!(store.get_spans("gone_done").await.unwrap(), []);
    let left = RunSearch {
        workflow_id: Some("workflows/find/gone@1".to_owned()),
        tags: done.tags.clone(),
        limit: 10,
        now_ms: NOW,
        ..RunSearch::default()
    };
    let left = store.search_runs(&left).await.unwrap().runs;
    let left: Vec<&str> = left.iter().map(|row| row.id.as_str()).collect();
    assert_eq!(left, ["gone_open", "gone_keyed", "gone_child"]);
    // A day later nothing asks for the key's answer anymore.
    let later = NOW + 25 * 3_600_000;
    let gone = store
        .delete_runs(&["gone_keyed".to_owned()], later)
        .await
        .unwrap();
    assert_eq!(gone.deleted, ["gone_keyed"]);
}
