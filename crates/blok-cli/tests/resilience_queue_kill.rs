//! Resilience 2: `@blok/queue` (sql) under load while replicas are killed with SIGKILL in the
//! middle of jobs. Three `blokctl serve --workers` replicas consume the `payments` queue; every
//! few seconds one is killed and started again. Every job must be delivered exactly once: one
//! completed run (`job:<id>`) and one row per charge. Run with `scripts/resilience/run.sh queue`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod resilience_common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use resilience_common::{Audit, Db, Pg, Replica, as_i64, client, enqueue_job, now_ms};
use serde_json::{Value, json};

const PORTS: [u16; 3] = [3172, 3173, 3174];

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

#[tokio::test]
#[ignore = "about 4 minutes: scripts/resilience/run.sh queue"]
async fn queue_jobs_are_delivered_exactly_once_while_replicas_are_killed() {
    delivered_exactly_once_under_kills("queue-kill", false).await;
}

/// CLOUD-4: the same under queue model 2 (ADR 0051): the ranked `SKIP LOCKED` claim, backoff and
/// dead letters lose and double nothing, and no job that succeeds ends among the dead letters.
#[tokio::test]
#[ignore = "about 4 minutes: scripts/resilience/run.sh queue"]
async fn dead_letter_queue_jobs_are_delivered_exactly_once_while_replicas_are_killed() {
    delivered_exactly_once_under_kills("queue-kill-dlq", true).await;
}

/// Rewrites the `queue` trigger of the workflow that delivers the jobs.
fn set_queue(dir: &std::path::Path, queue: &Value) {
    let file = dir.join("workflows/v1/deliver/deliver.json");
    let raw = std::fs::read_to_string(&file).unwrap();
    let mut wf: Value = serde_json::from_str(&raw).unwrap();
    wf["trigger"]["queue"] = queue.clone();
    std::fs::write(&file, serde_json::to_string_pretty(&wf).unwrap()).unwrap();
}

async fn delivered_exactly_once_under_kills(label: &str, dead_letter: bool) {
    let pg = Pg::init(label);
    let db = Db::connect(&pg.url).await;
    db.create_charges().await;
    let dir = resilience_common::project(label, &["@blok/queue"]).await;
    if dead_letter {
        set_queue(&dir, &json!({ "name": "payments", "deadLetter": true }));
    }
    let mut replicas = Vec::new();
    for port in PORTS {
        replicas.push(Replica::start(&dir, &pg.url, port).await);
    }
    let prefix = format!("queue-{}", now_ms());
    let jobs = env_usize("BLOK_RES_JOBS", 300);
    let started = Instant::now();
    let bases: Vec<String> = replicas.iter().map(|r| r.base.clone()).collect();
    let enqueued = enqueue(&bases, &prefix, jobs).await;
    assert_eq!(enqueued, jobs, "not every job was accepted");

    let (kills, steady) = chaos(
        &db,
        &dir,
        &pg.url,
        &mut replicas,
        (&prefix, started, env_usize("BLOK_RES_KILLS", 6)),
    )
    .await;
    let open = "SELECT COUNT(*) AS n FROM blok_dispatch WHERE payload_json LIKE $1 \
                AND status <> 'completed'";
    let mine = vec![json!(format!("%{prefix}%"))];
    let deadline = Instant::now() + Duration::from_mins(5);
    while db.count(open, mine.clone()).await > 0 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let drained_s = started.elapsed().as_secs_f64();
    let audit = resilience_common::settle(&db, "deliver", &prefix, 120).await;
    report(&db, &prefix, &audit, (jobs, &kills, drained_s, steady)).await;

    check(&db, &prefix, &audit, jobs).await;
    if dead_letter {
        let dead = db
            .count(
                "SELECT COUNT(*) AS n FROM blok_dispatch_dead WHERE payload_json LIKE $1",
                vec![json!(format!("%{prefix}%"))],
            )
            .await;
        assert_eq!(dead, 0, "jobs that succeeded went to the dead letters");
    }
}

/// Every job once: one dispatch row, completed; one completed run; one row per charge.
async fn check(db: &Db, prefix: &str, audit: &Audit, jobs: usize) {
    let mine = vec![json!(format!("%{prefix}%"))];
    let open = "SELECT COUNT(*) AS n FROM blok_dispatch WHERE payload_json LIKE $1 \
                AND status <> 'completed'";
    let rows = db
        .count(
            "SELECT COUNT(*) AS n FROM blok_dispatch WHERE payload_json LIKE $1",
            mine.clone(),
        )
        .await;
    assert_eq!(
        rows,
        i64::try_from(jobs).unwrap(),
        "dispatch rows lost or doubled"
    );
    assert_eq!(db.count(open, mine).await, 0, "jobs never completed");
    assert_eq!(
        audit.runs.len(),
        jobs,
        "jobs without a run: {:?}",
        audit.errors
    );
    assert!(
        audit.doubled_runs().is_empty(),
        "jobs with two runs: {:?}",
        audit.doubled_runs()
    );
    assert_eq!(
        audit.unfinished(),
        0,
        "runs not completed: {:?}",
        audit.errors
    );
    assert!(
        audit.lost_effects().is_empty(),
        "completed without both charges: {:?}",
        audit.lost_effects()
    );
    assert!(
        audit.doubled().is_empty(),
        "charges made twice: {:?}",
        audit.doubled()
    );
}

/// Enqueues `jobs` jobs through `POST /queues/payments/jobs`, 8 producers spread over the
/// replicas; how many were accepted (202).
async fn enqueue(bases: &[String], prefix: &str, jobs: usize) -> usize {
    let next = Arc::new(AtomicUsize::new(0));
    let accepted = Arc::new(AtomicUsize::new(0));
    let producers: Vec<_> = (0..8)
        .map(|_| {
            let (next, accepted, bases) = (next.clone(), accepted.clone(), bases.to_vec());
            let prefix = prefix.to_owned();
            tokio::spawn(async move {
                let client = client();
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= jobs {
                        break;
                    }
                    let url = format!("{}/queues/payments/jobs", bases[i % bases.len()]);
                    let body = json!({ "order": format!("{prefix}-{i}"), "ms": 200, "hold": 200 });
                    let answer = enqueue_job(&client, &url, &body).await;
                    if answer.status == 202 {
                        accepted.fetch_add(1, Ordering::Relaxed);
                    } else {
                        eprintln!("enqueue {i}: {} {}", answer.status, answer.body);
                    }
                }
            })
        })
        .collect();
    for producer in producers {
        producer.await.unwrap();
    }
    accepted.load(Ordering::Relaxed)
}

/// Kills one replica (in turn) with SIGKILL every 8 s, `kills` times, and starts it again on its
/// port; for each kill, the jobs the killed process held at that moment, and the jobs per second
/// the replicas completed before the first kill.
async fn chaos(
    db: &Db,
    dir: &std::path::Path,
    dsn: &str,
    replicas: &mut [Replica],
    (prefix, started, kills): (&str, Instant, usize),
) -> (Vec<i64>, f64) {
    let mut held_at_kill = Vec::new();
    let mut steady = 0.0;
    for k in 0..kills {
        tokio::time::sleep(Duration::from_secs(8)).await;
        if k == 0 {
            let done = db
                .count(
                    "SELECT COUNT(*) AS n FROM blok_dispatch WHERE payload_json LIKE $1 \
                     AND status = 'completed'",
                    vec![json!(format!("%{prefix}%"))],
                )
                .await;
            #[allow(clippy::cast_precision_loss)]
            let rate = done as f64 / started.elapsed().as_secs_f64();
            steady = rate;
        }
        let i = k % replicas.len();
        let pid = replicas[i].pid();
        let held = db
            .count(
                "SELECT COUNT(*) AS n FROM blok_dispatch WHERE status = 'claimed' \
                 AND claimed_by LIKE $1",
                vec![json!(format!("%-{pid}"))],
            )
            .await;
        replicas[i].kill9();
        held_at_kill.push(held);
        replicas[i] = Replica::start(dir, dsn, PORTS[i]).await;
    }
    (held_at_kill, steady)
}

async fn report(
    db: &Db,
    prefix: &str,
    audit: &Audit,
    (jobs, kills, drained_s, steady): (usize, &[i64], f64, f64),
) {
    let attempts = db
        .rows(
            "SELECT attempts, COUNT(*) AS n FROM blok_dispatch WHERE payload_json LIKE $1 \
             GROUP BY attempts ORDER BY attempts",
            vec![json!(format!("%{prefix}%"))],
        )
        .await;
    let attempts: Vec<(i64, i64)> = attempts
        .iter()
        .map(|r| (as_i64(&r["attempts"]), as_i64(&r["n"])))
        .collect();
    // A repeat seconds apart is a replay after a kill; a repeat within the lease is two holders.
    let gaps = db
        .rows(
            "SELECT order_id, step, COUNT(*) AS n, MAX(at_ms) - MIN(at_ms) AS gap_ms \
             FROM res_charges WHERE order_id LIKE $1 GROUP BY order_id, step HAVING COUNT(*) > 1",
            vec![json!(format!("{prefix}%"))],
        )
        .await;
    let gaps: Vec<Value> = gaps.into_iter().map(Value::Object).collect();
    #[allow(clippy::cast_precision_loss)]
    let rate = jobs as f64 / drained_s;
    println!(
        "RESULT queue-kill: jobs={jobs} kills={} held_at_kill={kills:?} drained_in={drained_s:.1}s \
         ({rate:.1} jobs/s; {steady:.1} jobs/s before the first kill) runs={:?} generations={:?} dispatch_attempts={attempts:?} \
         doubled={} doubled_runs={} lost_effects={} unfinished={} duplicates={gaps:?} errors={:?}",
        kills.len(),
        audit.status_counts(),
        audit.generations(),
        audit.doubled().len(),
        audit.doubled_runs().len(),
        audit.lost_effects().len(),
        audit.unfinished(),
        audit.errors.iter().take(5).collect::<Vec<_>>(),
    );
}

/// CLOUD-5: a job's claim, its run's row and its acknowledgement commit without waiting for the
/// disk, so a crash of Postgres may lose the last of them. No job is lost or charged twice.
#[tokio::test]
#[ignore = "about 2 minutes: scripts/resilience/run.sh queue"]
async fn jobs_are_delivered_exactly_once_while_postgres_crashes() {
    let pg = Pg::init("queue-pg-crash");
    let db = Db::connect(&pg.url).await;
    db.create_charges().await;
    let dir = resilience_common::project("queue-pg-crash", &["@blok/queue"]).await;
    let queue = json!({ "name": "payments", "deadLetter": true, "concurrency": 4 });
    set_queue(&dir, &queue);
    let mut replicas = Vec::new();
    for port in &PORTS[..2] {
        replicas.push(Replica::start(&dir, &pg.url, *port).await);
    }
    let prefix = format!("crash-{}", now_ms());
    let jobs = env_usize("BLOK_RES_JOBS", 300);
    let bases: Vec<String> = replicas.iter().map(|r| r.base.clone()).collect();
    assert_eq!(enqueue(&bases, &prefix, jobs).await, jobs);
    let done = "SELECT COUNT(*) AS n FROM blok_dispatch WHERE payload_json LIKE $1 \
                AND status = 'completed'";
    let mine = vec![json!(format!("%{prefix}%"))];
    let all = i64::try_from(jobs).unwrap();
    let mut crashes = 0;
    while crashes < 4 {
        tokio::time::sleep(Duration::from_secs(3)).await;
        if db.count(done, mine.clone()).await == all {
            break;
        }
        pg.stop("immediate");
        pg.start();
        crashes += 1;
    }
    assert!(crashes > 0, "the jobs finished before the first crash");
    db.wait_for(done, &mine, all, 240).await;
    let audit = resilience_common::settle(&db, "deliver", &prefix, 120).await;
    check(&db, &prefix, &audit, jobs).await;
}

/// The claim of a job (`blok_dispatch`, 30 s) is taken a moment before its run's lease (30 s),
/// so after a SIGKILL the claim runs out first: by the few milliseconds between them, or by the
/// clock skew between two machines. Here the claim is made to run out first on purpose. The
/// replica that claims the job again must still get it finished, not drop it.
#[tokio::test]
#[ignore = "about 2 minutes: scripts/resilience/run.sh queue"]
async fn a_job_whose_claim_runs_out_before_its_run_lease_is_not_lost() {
    let pg = Pg::init("queue-claim-first");
    let db = Db::connect(&pg.url).await;
    db.create_charges().await;
    let dir = resilience_common::project("queue-claim-first", &["@blok/queue"]).await;
    let mut a = Replica::start(&dir, &pg.url, PORTS[0]).await;
    let b = Replica::start(&dir, &pg.url, PORTS[1]).await;
    let order = format!("claim-first-{}", now_ms());
    let body = json!({ "order": order, "ms": 15_000, "hold": 0 });
    let answer = enqueue_job(
        &client(),
        &format!("{}/queues/payments/jobs", a.base),
        &body,
    )
    .await;
    assert_eq!(answer.status, 202, "{:?}", answer.body);
    let mine = vec![json!(order)];
    let first = "SELECT COUNT(*) AS n FROM res_charges WHERE order_id = $1";
    assert_eq!(
        db.wait_for(first, &mine, 1, 30).await,
        1,
        "the job never started"
    );
    let held = "SELECT claimed_by FROM blok_dispatch WHERE payload_json LIKE $1";
    let like = vec![json!(format!("%{order}%"))];
    let holder = db.rows(held, like.clone()).await[0]["claimed_by"].clone();
    let holder = holder
        .as_str()
        .unwrap()
        .rsplit('-')
        .next()
        .unwrap()
        .to_owned();
    // Kill whichever replica holds the job, and let its claim run out before the run's lease.
    let survivor = if holder == a.pid().to_string() {
        a.kill9();
        &b
    } else {
        drop(b);
        &a
    };
    db.rows(
        "UPDATE blok_dispatch SET lease_until_ms = 1 WHERE payload_json LIKE $1",
        like.clone(),
    )
    .await;
    let done = "SELECT COUNT(*) AS n FROM blok_runs WHERE input_json LIKE $1 \
                AND workflow_id LIKE '%/deliver@%' AND status = 'completed'";
    let finished = db.wait_for(done, &like, 1, 120).await;
    let state = db
        .rows(
            "SELECT d.status AS job, d.attempts, r.status AS run, r.next_at_ms, r.lease_until_ms \
             FROM blok_dispatch d LEFT JOIN blok_runs r ON r.run_id = 'job:' || d.id \
             WHERE d.payload_json LIKE $1",
            like,
        )
        .await;
    let audit = Audit::read(&db, "deliver", &order).await;
    println!(
        "RESULT queue-claim-first: run_completed={finished} job_and_run={state:?} charges={:?}",
        audit.charges
    );
    assert_eq!(finished, 1, "the job was dropped:\n{}", survivor.log());
    assert!(audit.doubled().is_empty(), "{:?}", audit.doubled());
}
