//! Portable ANSI SQL DDL shared verbatim by SQLite 3.24+ and PostgreSQL 14+.
//!
//! Uses only portable types (`TEXT`, `BIGINT`, `DOUBLE PRECISION`) and explicit keys so
//! zero dialect-specific `AUTOINCREMENT`, `BIGSERIAL`, `JSONB`, or `TIMESTAMPTZ` diverges.
//!
//! The host schema is an ordered list of migrations, each applied once and recorded in
//! `blok_schema_migrations` with scope `host` (ADR 0022). A schema change is a new entry, never an
//! edit of an applied one.

/// One step of the host schema.
pub struct Migration {
    pub version: i64,
    pub name: &'static str,
    pub statements: &'static [&'static str],
    /// Run after `statements` on Postgres only (triggers and functions SQLite has no form of).
    pub postgres: &'static [&'static str],
}

impl Migration {
    /// Run after `statements` on SQLite only (its own trigger syntax).
    pub fn sqlite(&self) -> &'static [&'static str] {
        if self.version == SECRETS_VERSION {
            SECRETS_SQLITE
        } else {
            &[]
        }
    }
}

/// The version of the `db` connection store's tables.
const SECRETS_VERSION: i64 = 28;

/// The control table's scope for the tables this crate owns; apps use their own name (BETA-15).
pub const HOST_SCOPE: &str = "host";

pub const MIGRATIONS_TABLE: &str = "CREATE TABLE IF NOT EXISTS blok_schema_migrations (
    scope TEXT NOT NULL,
    version BIGINT NOT NULL,
    name TEXT NOT NULL,
    applied_at_ms BIGINT NOT NULL,
    PRIMARY KEY (scope, version)
)";

pub const HOST_MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "initial",
        statements: INITIAL,
        postgres: &[],
    },
    Migration {
        version: 2,
        name: "stored_plans",
        statements: &[
            "CREATE TABLE blok_workflow_plans (
                plan_hash TEXT PRIMARY KEY,
                workflow_id TEXT NOT NULL,
                ir_json TEXT NOT NULL,
                created_at_ms BIGINT NOT NULL
            )",
            "ALTER TABLE blok_runs ADD COLUMN plan_hash TEXT",
        ],
        postgres: &[],
    },
    Migration {
        version: 3,
        name: "run_leases",
        statements: &[
            "ALTER TABLE blok_runs ADD COLUMN owner TEXT",
            "ALTER TABLE blok_runs ADD COLUMN generation BIGINT NOT NULL DEFAULT 0",
            "ALTER TABLE blok_runs ADD COLUMN attempt BIGINT NOT NULL DEFAULT 0",
            "ALTER TABLE blok_runs ADD COLUMN lease_until_ms BIGINT",
            "ALTER TABLE blok_runs ADD COLUMN next_at_ms BIGINT",
            // Runs left `running` by an older blokctl stay unclaimed: their process may still be alive.
            "UPDATE blok_runs SET next_at_ms = wakeup_at_ms WHERE status = 'waiting'",
            "CREATE INDEX blok_runs_claimable ON blok_runs (next_at_ms)
             WHERE status IN ('running', 'waiting')",
        ],
        postgres: &[],
    },
    Migration {
        version: 4,
        name: "run_events",
        statements: &[
            "CREATE TABLE blok_run_events (
                run_id TEXT NOT NULL,
                generation BIGINT NOT NULL,
                step_key TEXT NOT NULL,
                kind TEXT NOT NULL,
                at_ms BIGINT NOT NULL,
                detail TEXT,
                PRIMARY KEY (run_id, generation, step_key, kind)
            )",
            // A step row is its `succeeded` event: who wrote it first, and when.
            "ALTER TABLE blok_run_steps ADD COLUMN generation BIGINT",
            "ALTER TABLE blok_run_steps ADD COLUMN at_ms BIGINT",
        ],
        postgres: &[],
    },
    Migration {
        version: 5,
        name: "run_signals",
        statements: &[
            "ALTER TABLE blok_runs ADD COLUMN run_key TEXT",
            // At most one unfinished run per key (ADR 0022).
            "CREATE UNIQUE INDEX blok_runs_open_key ON blok_runs (run_key)
                WHERE status IN ('running', 'waiting')",
            "CREATE TABLE blok_run_signals (
                run_id TEXT NOT NULL,
                dedupe_key TEXT NOT NULL,
                name TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                at_ms BIGINT NOT NULL,
                taken_by TEXT,
                PRIMARY KEY (run_id, dedupe_key)
            )",
        ],
        postgres: &[],
    },
    Migration {
        version: 6,
        name: "app_migrations_and_retention",
        statements: &[
            // An app migration records the checksum of the file it ran (ADR 0029).
            "ALTER TABLE blok_schema_migrations ADD COLUMN checksum TEXT",
            // Retention finds finished runs by age, and plans still in use, without a scan. The
            // status list must match `retention::FINISHED` word for word, or the planner skips it.
            "CREATE INDEX blok_runs_finished ON blok_runs (updated_at_ms)
                WHERE status IN ('completed', 'failed', 'compensated', 'abandoned')",
            "CREATE INDEX blok_runs_plan ON blok_runs (plan_hash)",
            "CREATE INDEX blok_workflow_plans_age
                ON blok_workflow_plans (workflow_id, created_at_ms)",
        ],
        postgres: &[],
    },
    Migration {
        version: 7,
        name: "delayed_jobs",
        statements: &[
            // A job `queue/enqueue@1` put off (`delay`, `runAt`) is not claimed before then.
            "ALTER TABLE blok_dispatch ADD COLUMN run_after_ms BIGINT",
        ],
        postgres: &[],
    },
    Migration {
        version: 8,
        name: "concurrency_nodes",
        statements: CONCURRENCY,
        postgres: &[],
    },
    Migration {
        version: 9,
        name: "wake_notify",
        statements: &[],
        postgres: WAKE_NOTIFY,
    },
    Migration {
        version: 10,
        name: "queue_model_2",
        statements: QUEUE_MODEL_2,
        postgres: &[],
    },
    Migration {
        version: 11,
        name: "child_runs",
        // CLOUD-33: the run a `run/start@1` step started, and runs queued on a busy key.
        statements: &[
            "ALTER TABLE blok_runs ADD COLUMN parent_run_id TEXT",
            "CREATE INDEX IF NOT EXISTS blok_runs_queued ON blok_runs (run_key, created_at_ms)
                WHERE status = 'queued'",
        ],
        postgres: &[],
    },
    Migration {
        version: 12,
        name: "run_deadlines",
        // CLOUD-34: when a step with a `deadline` is due, and whether it alerted.
        statements: &[
            "CREATE TABLE IF NOT EXISTS blok_run_deadlines (
                run_id TEXT NOT NULL,
                step_key TEXT NOT NULL,
                due_at_ms BIGINT NOT NULL,
                alerted_at_ms BIGINT,
                PRIMARY KEY (run_id, step_key)
            )",
            "CREATE INDEX IF NOT EXISTS blok_run_deadlines_due ON blok_run_deadlines (due_at_ms)
                WHERE alerted_at_ms IS NULL",
        ],
        postgres: &[],
    },
    Migration {
        version: 13,
        name: "run_abandon",
        // CLOUD-35: who abandoned a stuck or failed run, why and when.
        statements: &[
            "ALTER TABLE blok_runs ADD COLUMN abandon_reason TEXT",
            "ALTER TABLE blok_runs ADD COLUMN abandoned_by TEXT",
            "ALTER TABLE blok_runs ADD COLUMN abandoned_at_ms BIGINT",
            // An `unwinding` run is claimable too, so the claim's index covers it.
            "DROP INDEX IF EXISTS blok_runs_claimable",
            "CREATE INDEX blok_runs_claimable ON blok_runs (next_at_ms)
             WHERE status IN ('running', 'waiting', 'unwinding')",
        ],
        postgres: &[],
    },
    Migration {
        version: 14,
        name: "streams",
        statements: STREAMS,
        postgres: STREAMS_WAKE,
    },
    Migration {
        version: 15,
        name: "kv",
        // CLOUD-17: `ctx.kv` (ADR 0050). A value is its JSON text; `version` grows on each write.
        statements: &[
            "CREATE TABLE IF NOT EXISTS blok_kv (
                kv_key TEXT PRIMARY KEY,
                value_json TEXT NOT NULL,
                version BIGINT NOT NULL,
                expires_at_ms BIGINT,
                updated_at_ms BIGINT NOT NULL
            )",
            "CREATE INDEX IF NOT EXISTS blok_kv_expiry ON blok_kv (expires_at_ms)
                WHERE expires_at_ms IS NOT NULL",
        ],
        postgres: &[],
    },
    Migration {
        version: 16,
        name: "outside_spans",
        statements: OUTSIDE_SPANS,
        postgres: &[],
    },
    Migration {
        version: 17,
        name: "alerting",
        // CLOUD-16 (ADR 0047): the alerts `blok-alerting` evaluates and the silences over them.
        statements: ALERTING,
        postgres: &[],
    },
    Migration {
        version: 18,
        name: "signal_dedupe",
        // BLOK-225: a signal sent again by run key once its run has ended is found by its dedupe
        // key; a key can have any number of ended runs, a dedupe key has a row or a few.
        statements: &[
            "CREATE INDEX IF NOT EXISTS blok_run_signals_dedupe ON blok_run_signals (dedupe_key)",
        ],
        postgres: &[],
    },
    Migration {
        version: 19,
        name: "fewer_run_index_writes",
        statements: &[],
        postgres: FEWER_RUN_INDEX_WRITES,
    },
    Migration {
        version: 20,
        name: "live_queue_index",
        // BLOK-243: the FIFO claim reads the live jobs of a queue in order. By status it sorted the
        // whole backlog at each claim, so a queue that fell behind never caught up. Jobs that ran
        // are looked up by age alone, for retention.
        statements: &[
            "DROP INDEX IF EXISTS idx_blok_dispatch_queue",
            "CREATE INDEX blok_dispatch_live ON blok_dispatch (queue, created_at_ms, id)
                WHERE status <> 'completed'",
            "CREATE INDEX blok_dispatch_completed ON blok_dispatch (created_at_ms)
                WHERE status = 'completed'",
        ],
        postgres: &[],
    },
    Migration {
        version: 21,
        name: "stream_sources",
        // BLOK-264 (ADR 0061): who listens to a broker for a stream, and where it is in it. The
        // cursor moves in the transaction that stores the messages.
        statements: &["CREATE TABLE IF NOT EXISTS blok_stream_sources (
                stream TEXT PRIMARY KEY,
                node TEXT NOT NULL,
                cursor_json TEXT,
                delivered BIGINT NOT NULL DEFAULT 0,
                owner TEXT,
                lease_until_ms BIGINT,
                attempts BIGINT NOT NULL DEFAULT 0,
                last_error_json TEXT,
                updated_at_ms BIGINT NOT NULL
            )"],
        postgres: &[],
    },
    Migration {
        version: 22,
        name: "fair_queues",
        statements: FAIR_QUEUES,
        postgres: &[],
    },
    Migration {
        version: 23,
        name: "wake_after_commit",
        statements: &[],
        postgres: WAKE_AFTER_COMMIT,
    },
    Migration {
        version: 24,
        name: "socket_presence",
        statements: SOCKETS,
        postgres: &[],
    },
    Migration {
        version: 25,
        name: "run_durations",
        // BLOK-406: how many runs of a workflow took how long, in windows of ten minutes, with the
        // bounds `DURATION_BOUNDS_MS` had then. Each run is in one of these columns, not in every
        // one above it.
        statements: &["CREATE TABLE IF NOT EXISTS blok_run_durations (
                window_start_ms BIGINT NOT NULL,
                workflow_id TEXT NOT NULL,
                ms_1 BIGINT NOT NULL,
                ms_2_5 BIGINT NOT NULL,
                ms_5 BIGINT NOT NULL,
                ms_10 BIGINT NOT NULL,
                ms_25 BIGINT NOT NULL,
                ms_50 BIGINT NOT NULL,
                ms_100 BIGINT NOT NULL,
                ms_250 BIGINT NOT NULL,
                ms_500 BIGINT NOT NULL,
                ms_1000 BIGINT NOT NULL,
                ms_2500 BIGINT NOT NULL,
                ms_5000 BIGINT NOT NULL,
                ms_10000 BIGINT NOT NULL,
                ms_30000 BIGINT NOT NULL,
                ms_over BIGINT NOT NULL,
                PRIMARY KEY (window_start_ms, workflow_id)
            )"],
        postgres: &[],
    },
    Migration {
        version: 26,
        name: "run_cancel",
        statements: RUN_CANCEL,
        postgres: &[],
    },
    // BLOK-417: the run a run runs again, and who asked.
    Migration {
        version: 27,
        name: "run_retry_of",
        statements: &[
            "ALTER TABLE blok_runs ADD COLUMN retry_of TEXT",
            "ALTER TABLE blok_runs ADD COLUMN retried_by TEXT",
        ],
        postgres: &[],
    },
    Migration {
        version: SECRETS_VERSION,
        name: "secrets",
        // CLOUD-21 (ADR 0055): the `db` connection store, its versions, read log and audit.
        statements: SECRETS,
        postgres: SECRETS_POSTGRES,
    },
    Migration {
        version: 29,
        name: "accounts",
        statements: ACCOUNTS,
        postgres: ACCOUNTS_POSTGRES,
    },
    Migration {
        version: 30,
        name: "run_failures",
        // BLOK-418 (ADR 0075): failures the workflows with a `runs` trigger hear about.
        statements: &[
            "CREATE TABLE IF NOT EXISTS blok_run_failures (
                run_id TEXT NOT NULL,
                kind TEXT NOT NULL,
                workflow_id TEXT NOT NULL,
                step TEXT NOT NULL,
                node TEXT NOT NULL,
                code TEXT NOT NULL,
                message TEXT NOT NULL,
                attempt BIGINT NOT NULL,
                started_at_ms BIGINT NOT NULL,
                at_ms BIGINT NOT NULL,
                due_at_ms BIGINT NOT NULL,
                told_at_ms BIGINT,
                PRIMARY KEY (run_id, kind)
            )",
            "CREATE INDEX IF NOT EXISTS blok_run_failures_due ON blok_run_failures (due_at_ms)
                WHERE told_at_ms IS NULL",
            "CREATE INDEX IF NOT EXISTS blok_run_failures_told
                ON blok_run_failures (workflow_id, kind, code, told_at_ms)",
            "CREATE INDEX IF NOT EXISTS blok_run_failures_at ON blok_run_failures (at_ms)",
        ],
        postgres: &[],
    },
    // BLOK-421: how long a run was suspended by its waits, or in line for its key.
    Migration {
        version: 31,
        name: "run_waited",
        statements: &["ALTER TABLE blok_runs ADD COLUMN waited_ms BIGINT NOT NULL DEFAULT 0"],
        postgres: &[],
    },
    Migration {
        version: 32,
        name: "run_search",
        statements: RUN_SEARCH,
        postgres: &[],
    },
    Migration {
        version: 33,
        name: "ai_usage",
        // BLOK-424 (ADR 0077): tokens and cost of the calls to AI models, by day and by run.
        statements: &[
            "CREATE TABLE IF NOT EXISTS blok_ai_usage (
                day_ms BIGINT NOT NULL,
                workflow_id TEXT NOT NULL,
                node TEXT NOT NULL,
                model TEXT NOT NULL,
                connection TEXT NOT NULL,
                calls BIGINT NOT NULL,
                input_tokens BIGINT NOT NULL,
                output_tokens BIGINT NOT NULL,
                cache_read_tokens BIGINT NOT NULL,
                cache_write_tokens BIGINT NOT NULL,
                cost_nanos BIGINT NOT NULL,
                unpriced_calls BIGINT NOT NULL,
                PRIMARY KEY (day_ms, workflow_id, node, model, connection)
            )",
            "CREATE TABLE IF NOT EXISTS blok_ai_run_usage (
                run_id TEXT NOT NULL,
                model TEXT NOT NULL,
                calls BIGINT NOT NULL,
                input_tokens BIGINT NOT NULL,
                output_tokens BIGINT NOT NULL,
                cache_read_tokens BIGINT NOT NULL,
                cache_write_tokens BIGINT NOT NULL,
                cost_nanos BIGINT NOT NULL,
                unpriced_calls BIGINT NOT NULL,
                at_ms BIGINT NOT NULL,
                PRIMARY KEY (run_id, model)
            )",
            "CREATE INDEX IF NOT EXISTS blok_ai_run_usage_at ON blok_ai_run_usage (at_ms)",
        ],
        postgres: &[],
    },
    // BLOK-496: how many times a stream's group was moved back, so its records run anew.
    Migration {
        version: 34,
        name: "stream_replays",
        statements: &[
            "ALTER TABLE blok_stream_offsets ADD COLUMN replays BIGINT NOT NULL DEFAULT 0",
        ],
        postgres: &[],
    },
    // BLOK-447: the steps whose connection a service refused, until one gets through with it.
    Migration {
        version: 35,
        name: "connection_refusals",
        statements: &["CREATE TABLE IF NOT EXISTS blok_connection_refusals (
                connection TEXT NOT NULL,
                workflow TEXT NOT NULL,
                step TEXT NOT NULL,
                node TEXT NOT NULL,
                code TEXT NOT NULL,
                run_id TEXT,
                since_ms BIGINT NOT NULL,
                last_ms BIGINT NOT NULL,
                PRIMARY KEY (connection, workflow, step)
            )"],
        postgres: &[],
    },
    // BLOK-449: what the project was at each release, as what changed since the one before.
    Migration {
        version: 36,
        name: "releases",
        statements: &[
            "CREATE TABLE IF NOT EXISTS blok_releases (
                number BIGINT PRIMARY KEY,
                hash TEXT NOT NULL,
                at_ms BIGINT NOT NULL,
                about TEXT NOT NULL
            )",
            "CREATE TABLE IF NOT EXISTS blok_release_items (
                kind TEXT NOT NULL,
                id TEXT NOT NULL,
                number BIGINT NOT NULL,
                change TEXT NOT NULL,
                hash TEXT NOT NULL,
                about TEXT NOT NULL,
                PRIMARY KEY (kind, id, number)
            )",
            "CREATE INDEX IF NOT EXISTS blok_release_items_number ON blok_release_items (number)",
            "CREATE TABLE IF NOT EXISTS blok_release_parts (
                hash TEXT PRIMARY KEY,
                body TEXT NOT NULL
            )",
        ],
        postgres: &[],
    },
    Migration {
        version: 37,
        name: "source_next_call",
        // BLOK-472 (ADR 0061): when a source that polls is called again, and the inputs that is for.
        statements: &[
            "ALTER TABLE blok_stream_sources ADD COLUMN next_at_ms BIGINT",
            "ALTER TABLE blok_stream_sources ADD COLUMN next_for TEXT",
        ],
        postgres: &[],
    },
    Migration {
        version: 38,
        name: "studio_access",
        statements: STUDIO_ACCESS,
        postgres: &[],
    },
    Migration {
        version: 39,
        name: "run_durations_finer",
        // BLOK-526: parts of the columns `ms_500`, `ms_1000`, `ms_2500` and `ms_5000`, whose runs
        // still count there. NULL where an older BLOK began the row and did not tell them apart.
        statements: &[
            "ALTER TABLE blok_run_durations ADD COLUMN ms_350 BIGINT",
            "ALTER TABLE blok_run_durations ADD COLUMN ms_750 BIGINT",
            "ALTER TABLE blok_run_durations ADD COLUMN ms_1500 BIGINT",
            "ALTER TABLE blok_run_durations ADD COLUMN ms_2000 BIGINT",
            "ALTER TABLE blok_run_durations ADD COLUMN ms_3500 BIGINT",
        ],
        postgres: &[],
    },
    Migration {
        version: 40,
        name: "studio_asks",
        statements: STUDIO_ASKS,
        postgres: &[],
    },
];

/// Version 38 (BLOK-454): Studio's keys and sessions, by the hash of each secret, and who did what.
const STUDIO_ACCESS: &[&str] = &[
    "CREATE TABLE blok_studio_keys (
        id TEXT PRIMARY KEY,
        secret_hash TEXT NOT NULL UNIQUE,
        name TEXT NOT NULL,
        can TEXT NOT NULL,
        created_at_ms BIGINT NOT NULL,
        created_by TEXT,
        expires_at_ms BIGINT,
        cancelled_at_ms BIGINT,
        cancelled_by TEXT,
        last_used_at_ms BIGINT
    )",
    "CREATE TABLE blok_studio_sessions (
        session_hash TEXT PRIMARY KEY,
        key_id TEXT NOT NULL,
        created_at_ms BIGINT NOT NULL,
        expires_at_ms BIGINT NOT NULL
    )",
    "CREATE INDEX blok_studio_sessions_expiry ON blok_studio_sessions (expires_at_ms)",
    "CREATE TABLE blok_studio_failures (
        caller TEXT NOT NULL,
        window_ms BIGINT NOT NULL,
        tries BIGINT NOT NULL,
        PRIMARY KEY (caller, window_ms)
    )",
    "CREATE TABLE blok_studio_acts (
        id TEXT PRIMARY KEY,
        at_ms BIGINT NOT NULL,
        who TEXT NOT NULL,
        key_id TEXT,
        action TEXT NOT NULL,
        target TEXT NOT NULL,
        status BIGINT
    )",
    "CREATE INDEX blok_studio_acts_at ON blok_studio_acts (at_ms, id)",
];

/// Version 40 (BLOK-453): what a Studio in a process of its own asks of the app, and which processes
/// the app has.
const STUDIO_ASKS: &[&str] = &[
    "CREATE TABLE blok_studio_asks (
        id TEXT PRIMARY KEY,
        at_ms BIGINT NOT NULL,
        until_ms BIGINT NOT NULL,
        who TEXT NOT NULL,
        method TEXT NOT NULL,
        uri TEXT NOT NULL,
        idempotency_key TEXT,
        body TEXT NOT NULL,
        again BIGINT NOT NULL,
        for_app TEXT,
        tries BIGINT NOT NULL,
        taken_by TEXT,
        lease_until_ms BIGINT,
        status BIGINT,
        content_type TEXT,
        answer TEXT
    )",
    "CREATE TABLE blok_studio_apps (
        instance TEXT PRIMARY KEY,
        workers BIGINT NOT NULL,
        until_ms BIGINT NOT NULL
    )",
];

/// Version 32 (BLOK-423, BLOK-435): who started a run, what it is about and its number among the
/// runs of its workflow, and the indexes its lists read in their order. `durable` is 1 on the
/// history of a journaled run, so the indexes of the ones that kept no journal hold only those.
const RUN_SEARCH: &[&str] = &[
    "ALTER TABLE blok_runs ADD COLUMN started_by TEXT",
    "ALTER TABLE blok_runs ADD COLUMN subject TEXT",
    "ALTER TABLE blok_trace_runs ADD COLUMN started_by TEXT",
    "ALTER TABLE blok_trace_runs ADD COLUMN subject TEXT",
    "ALTER TABLE blok_trace_runs ADD COLUMN durable BIGINT",
    // The name `#` is the run's number. `durable` is 1 when the run is in the journal, so a list by
    // tag reads each table through only the tags of its own runs.
    "CREATE TABLE IF NOT EXISTS blok_run_tags (
        run_id TEXT NOT NULL,
        name TEXT NOT NULL,
        value TEXT NOT NULL,
        started_at_ms BIGINT NOT NULL,
        durable BIGINT NOT NULL,
        PRIMARY KEY (run_id, name)
    )",
    "CREATE INDEX IF NOT EXISTS blok_run_tags_value
        ON blok_run_tags (value, name, durable, started_at_ms DESC, run_id)",
    "CREATE TABLE IF NOT EXISTS blok_run_numbers (
        workflow_id TEXT PRIMARY KEY,
        last BIGINT NOT NULL
    )",
    "CREATE INDEX blok_runs_listed ON blok_runs (created_at_ms DESC, run_id)",
    "CREATE INDEX blok_runs_of_workflow ON blok_runs (workflow_id, created_at_ms DESC, run_id)",
    "CREATE INDEX blok_runs_not_completed ON blok_runs (created_at_ms DESC, run_id)
        WHERE status <> 'completed'",
    "CREATE INDEX blok_trace_runs_plain ON blok_trace_runs (started_at_ms DESC, run_id)
        WHERE durable IS NULL",
    "CREATE INDEX blok_trace_runs_plain_of
        ON blok_trace_runs (workflow_id, started_at_ms DESC, run_id) WHERE durable IS NULL",
    "CREATE INDEX blok_trace_runs_plain_failed
        ON blok_trace_runs (started_at_ms DESC, run_id) WHERE durable IS NULL AND ok = 0",
];

/// Version 26 (BLOK-416): who asked to stop a run, why, when and whether it undoes its steps; the
/// runs a run started, and the ones a `run/cancel@1` step stopped, found without a scan. The
/// status list of `blok_runs_finished` must match `retention::FINISHED` word for word.
const RUN_CANCEL: &[&str] = &[
    "ALTER TABLE blok_runs ADD COLUMN cancel_reason TEXT",
    "ALTER TABLE blok_runs ADD COLUMN cancelled_by TEXT",
    "ALTER TABLE blok_runs ADD COLUMN cancel_at_ms BIGINT",
    "ALTER TABLE blok_runs ADD COLUMN cancel_undo BIGINT",
    "CREATE INDEX blok_runs_children ON blok_runs (parent_run_id)
        WHERE parent_run_id IS NOT NULL",
    "CREATE INDEX blok_runs_cancelled_by ON blok_runs (cancelled_by)
        WHERE cancelled_by IS NOT NULL",
    "DROP INDEX IF EXISTS blok_runs_finished",
    "CREATE INDEX blok_runs_finished ON blok_runs (updated_at_ms)
        WHERE status IN ('completed', 'failed', 'compensated', 'abandoned', 'cancelled')",
];

/// Version 29 (BLOK-414): the accounts connected by OAuth and the sign-ins under way. `sealed`
/// holds the tokens under `BLOK_SECRETS_KEY`; `generation` grows with each new token, and a write
/// names the one it read. 0 in a time column means never.
const ACCOUNTS: &[&str] = &[
    "CREATE TABLE blok_accounts (
        name TEXT PRIMARY KEY,
        state TEXT NOT NULL,
        since_ms BIGINT NOT NULL,
        generation BIGINT NOT NULL,
        sealed TEXT,
        renewable BIGINT NOT NULL DEFAULT 0,
        expires_at_ms BIGINT NOT NULL DEFAULT 0,
        refresh_expires_at_ms BIGINT NOT NULL DEFAULT 0,
        refreshed_at_ms BIGINT NOT NULL DEFAULT 0,
        refused_at_ms BIGINT NOT NULL DEFAULT 0,
        next_try_ms BIGINT NOT NULL DEFAULT 0,
        failures BIGINT NOT NULL DEFAULT 0,
        lease_until_ms BIGINT NOT NULL DEFAULT 0,
        settings TEXT NOT NULL DEFAULT '',
        scopes TEXT NOT NULL DEFAULT '',
        account TEXT,
        connected_by TEXT,
        trouble TEXT
    )",
    "CREATE TABLE blok_account_logins (
        state_hash TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        sealed TEXT NOT NULL,
        created_by TEXT NOT NULL,
        ends_at_ms BIGINT NOT NULL,
        used_at_ms BIGINT NOT NULL DEFAULT 0,
        outcome TEXT
    )",
];

/// Every replica forgets an account's token the moment another one renews or disconnects it.
const ACCOUNTS_POSTGRES: &[&str] = &[
    "CREATE TRIGGER blok_accounts_changed AFTER UPDATE OF generation, state, refused_at_ms
     ON blok_accounts FOR EACH ROW EXECUTE FUNCTION blok_secret_changed()",
];

/// Version 28 (CLOUD-21, ADR 0055 §2): connections kept in the app's own database, sealed under
/// `BLOK_SECRETS_KEY`. A version is served only when it opens (its associated data names its row)
/// and the audit holds the write that made it. `blok_secret_reads` and `blok_secret_audit` are
/// append-only (triggers below) and hash-chained: `prev_hash` is unique, so two writers racing for
/// the same place in the chain cannot both land. Reads leave only by retention, which first
/// records a cut (`blok_secret_read_cuts`) the chain then starts from.
const SECRETS: &[&str] = &[
    "CREATE TABLE blok_secrets (
        name TEXT PRIMARY KEY,
        created_by TEXT NOT NULL,
        created_at_ms BIGINT NOT NULL
    )",
    "CREATE TABLE blok_secret_versions (
        name TEXT NOT NULL,
        version BIGINT NOT NULL,
        sealed TEXT,
        state TEXT NOT NULL,
        created_by TEXT NOT NULL,
        created_at_ms BIGINT NOT NULL,
        retire_at_ms BIGINT,
        PRIMARY KEY (name, version)
    )",
    "CREATE TABLE blok_secret_reads (
        id BIGINT PRIMARY KEY,
        at_ms BIGINT NOT NULL,
        name TEXT NOT NULL,
        version BIGINT NOT NULL,
        reader TEXT NOT NULL,
        run_id TEXT,
        step TEXT,
        replica TEXT NOT NULL,
        source TEXT NOT NULL,
        prev_hash TEXT NOT NULL UNIQUE,
        hash TEXT NOT NULL
    )",
    "CREATE INDEX blok_secret_reads_name ON blok_secret_reads (name, at_ms)",
    "CREATE TABLE blok_secret_read_cuts (
        upto_id BIGINT PRIMARY KEY,
        anchor_hash TEXT NOT NULL,
        at_ms BIGINT NOT NULL
    )",
    "CREATE TABLE blok_secret_audit (
        id BIGINT PRIMARY KEY,
        at_ms BIGINT NOT NULL,
        action TEXT NOT NULL,
        name TEXT NOT NULL,
        version BIGINT NOT NULL,
        actor TEXT NOT NULL,
        sealed_hash TEXT,
        prev_hash TEXT NOT NULL UNIQUE,
        hash TEXT NOT NULL
    )",
    "CREATE INDEX blok_secret_audit_name ON blok_secret_audit (name, version)",
];

const SECRETS_POSTGRES: &[&str] = &[
    "CREATE OR REPLACE FUNCTION blok_secret_append_only() RETURNS trigger LANGUAGE plpgsql AS $$
     BEGIN
       IF TG_OP = 'DELETE' AND TG_TABLE_NAME = 'blok_secret_reads' THEN
         IF OLD.id <= (SELECT COALESCE(MAX(upto_id), 0) FROM blok_secret_read_cuts) THEN
           RETURN OLD;
         END IF;
       END IF;
       RAISE EXCEPTION '% is append-only', TG_TABLE_NAME;
     END $$",
    "CREATE TRIGGER blok_secret_reads_append_only BEFORE UPDATE OR DELETE ON blok_secret_reads
     FOR EACH ROW EXECUTE FUNCTION blok_secret_append_only()",
    "CREATE TRIGGER blok_secret_reads_no_truncate BEFORE TRUNCATE ON blok_secret_reads
     FOR EACH STATEMENT EXECUTE FUNCTION blok_secret_append_only()",
    "CREATE TRIGGER blok_secret_audit_append_only BEFORE UPDATE OR DELETE ON blok_secret_audit
     FOR EACH ROW EXECUTE FUNCTION blok_secret_append_only()",
    "CREATE TRIGGER blok_secret_audit_no_truncate BEFORE TRUNCATE ON blok_secret_audit
     FOR EACH STATEMENT EXECUTE FUNCTION blok_secret_append_only()",
    "CREATE TRIGGER blok_secret_read_cuts_append_only BEFORE UPDATE OR DELETE
     ON blok_secret_read_cuts FOR EACH ROW EXECUTE FUNCTION blok_secret_append_only()",
    // Every replica's cache drops a connection the moment a version of it changes.
    "CREATE OR REPLACE FUNCTION blok_secret_changed() RETURNS trigger LANGUAGE plpgsql AS $$
     BEGIN PERFORM pg_notify('blok_secrets', NEW.name); RETURN NULL; END $$",
    "CREATE TRIGGER blok_secret_versions_changed AFTER INSERT OR UPDATE ON blok_secret_versions
     FOR EACH ROW EXECUTE FUNCTION blok_secret_changed()",
];

const SECRETS_SQLITE: &[&str] = &[
    "CREATE TRIGGER blok_secret_reads_no_update BEFORE UPDATE ON blok_secret_reads
     BEGIN SELECT RAISE(ABORT, 'blok_secret_reads is append-only'); END",
    "CREATE TRIGGER blok_secret_reads_no_delete BEFORE DELETE ON blok_secret_reads
     WHEN OLD.id > (SELECT COALESCE(MAX(upto_id), 0) FROM blok_secret_read_cuts)
     BEGIN SELECT RAISE(ABORT, 'blok_secret_reads is append-only'); END",
    "CREATE TRIGGER blok_secret_audit_no_update BEFORE UPDATE ON blok_secret_audit
     BEGIN SELECT RAISE(ABORT, 'blok_secret_audit is append-only'); END",
    "CREATE TRIGGER blok_secret_audit_no_delete BEFORE DELETE ON blok_secret_audit
     BEGIN SELECT RAISE(ABORT, 'blok_secret_audit is append-only'); END",
    "CREATE TRIGGER blok_secret_read_cuts_no_update BEFORE UPDATE ON blok_secret_read_cuts
     BEGIN SELECT RAISE(ABORT, 'blok_secret_read_cuts is append-only'); END",
    "CREATE TRIGGER blok_secret_read_cuts_no_delete BEFORE DELETE ON blok_secret_read_cuts
     BEGIN SELECT RAISE(ABORT, 'blok_secret_read_cuts is append-only'); END",
];

/// Version 24 (BLOK-373): the Socket.IO connections of a namespace with a `disconnect` node, and
/// the processes that serve them. `session_key` is what connections of one session share.
const SOCKETS: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS blok_socket_hosts (
        id TEXT PRIMARY KEY,
        until_ms BIGINT NOT NULL
    )",
    "CREATE TABLE IF NOT EXISTS blok_sockets (
        id TEXT PRIMARY KEY,
        host TEXT NOT NULL,
        namespace TEXT NOT NULL,
        session_key TEXT NOT NULL,
        session_json TEXT NOT NULL,
        opened_at_ms BIGINT NOT NULL,
        closed_at_ms BIGINT,
        attempts BIGINT NOT NULL DEFAULT 0
    )",
    "CREATE INDEX IF NOT EXISTS blok_sockets_host ON blok_sockets (host)",
    "CREATE INDEX IF NOT EXISTS blok_sockets_session ON blok_sockets (namespace, session_key)",
];

/// Version 22 (ADR 0063): what sets the jobs of a queue apart (`grp`, and lane and key in `slot`),
/// their order, and the limits of each level. A job with no `grp` is in none of the new indexes,
/// so other queues write nothing more than before.
const FAIR_QUEUES: &[&str] = &[
    "ALTER TABLE blok_dispatch ADD COLUMN grp TEXT",
    "ALTER TABLE blok_dispatch ADD COLUMN slot TEXT NOT NULL DEFAULT ''",
    "ALTER TABLE blok_dispatch ADD COLUMN pool TEXT NOT NULL DEFAULT ''",
    "ALTER TABLE blok_dispatch ADD COLUMN order_ms BIGINT",
    "ALTER TABLE blok_dispatch ADD COLUMN also_json TEXT",
    "CREATE INDEX blok_dispatch_fair ON blok_dispatch (queue, pool, grp, slot, order_ms, id)
        WHERE grp IS NOT NULL AND status = 'pending' AND run_after_ms IS NULL",
    "CREATE INDEX blok_dispatch_fair_due ON blok_dispatch (queue, run_after_ms)
        WHERE grp IS NOT NULL AND status = 'pending' AND run_after_ms IS NOT NULL",
    "CREATE INDEX blok_dispatch_fair_ttl ON blok_dispatch (queue, expires_at_ms)
        WHERE grp IS NOT NULL AND status = 'pending' AND expires_at_ms IS NOT NULL",
    "CREATE INDEX blok_dispatch_fair_running ON blok_dispatch (queue, grp, lease_until_ms)
        WHERE grp IS NOT NULL AND status = 'claimed'",
    // level: 0 the queue, 1 a group, 2 a lane, 3 a key. in_app: a workflow here runs the queue.
    "CREATE TABLE IF NOT EXISTS blok_queue_limits (
        queue TEXT NOT NULL,
        level BIGINT NOT NULL,
        grp TEXT NOT NULL,
        slot TEXT NOT NULL,
        total BIGINT,
        each BIGINT,
        in_app BIGINT NOT NULL DEFAULT 0,
        expires_at_ms BIGINT,
        PRIMARY KEY (queue, level, grp, slot)
    )",
];

/// Version 23 (BLOK-298), on Postgres: a connection of this process (`blok.wakes` is `host`) queues
/// work without a `NOTIFY` in its transaction, which would hold every other notifying commit back
/// until its own is on disk; the process sends it after the commit (`wake_send.rs`). For any other
/// writer the triggers of versions 9 and 14 notify as before.
const WAKE_AFTER_COMMIT: &[&str] = &[
    "DROP TRIGGER IF EXISTS blok_runs_wake ON blok_runs",
    "CREATE TRIGGER blok_runs_wake AFTER INSERT OR UPDATE OF next_at_ms ON blok_runs
     FOR EACH ROW WHEN (NEW.owner IS NULL AND NEW.next_at_ms IS NOT NULL
         AND NEW.status IN ('running', 'waiting')
         AND NEW.next_at_ms <= (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT + 1000
         AND current_setting('blok.wakes', true) IS DISTINCT FROM 'host')
     EXECUTE FUNCTION blok_wake_runs()",
    "DROP TRIGGER IF EXISTS blok_dispatch_wake ON blok_dispatch",
    "CREATE TRIGGER blok_dispatch_wake AFTER INSERT ON blok_dispatch
     FOR EACH STATEMENT WHEN (current_setting('blok.wakes', true) IS DISTINCT FROM 'host')
     EXECUTE FUNCTION blok_wake_queue()",
    "DROP TRIGGER IF EXISTS blok_stream_records_wake ON blok_stream_records",
    "CREATE TRIGGER blok_stream_records_wake AFTER INSERT ON blok_stream_records
     FOR EACH STATEMENT WHEN (current_setting('blok.wakes', true) IS DISTINCT FROM 'host')
     EXECUTE FUNCTION blok_wake_streams()",
];

/// Version 19 (BLOK-242), on Postgres: two index entries a run wrote for nothing. What looks for
/// unfinished runs fits the partial indexes `blok_runs_claimable` and `blok_runs_queued` (SQLite
/// still uses the old one), and a run with no key needs no entry among the open keys.
const FEWER_RUN_INDEX_WRITES: &[&str] = &[
    "DROP INDEX IF EXISTS idx_blok_runs_wakeup",
    "DROP INDEX IF EXISTS blok_runs_open_key",
    "CREATE UNIQUE INDEX blok_runs_open_key ON blok_runs (run_key)
        WHERE run_key IS NOT NULL AND status IN ('running', 'waiting')",
];

/// Version 17 (CLOUD-16): alert state and silences, metadata of the metrics store (ADR 0047). An
/// alert is its rule (`<group>/<alert>`) and label fingerprint, kept as JSON; a silence's window
/// is in columns so expired ones are deleted by index.
const ALERTING: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS blok_tsdb_alerts (
        rule TEXT NOT NULL,
        fingerprint TEXT NOT NULL,
        state TEXT NOT NULL,
        alert_json TEXT NOT NULL,
        updated_at_ms BIGINT NOT NULL,
        PRIMARY KEY (rule, fingerprint)
    )",
    "CREATE TABLE IF NOT EXISTS blok_tsdb_silences (
        id TEXT PRIMARY KEY,
        matchers_json TEXT NOT NULL,
        starts_at_ms BIGINT NOT NULL,
        ends_at_ms BIGINT NOT NULL,
        created_by TEXT NOT NULL,
        comment TEXT NOT NULL,
        updated_at_ms BIGINT NOT NULL
    )",
    "CREATE INDEX IF NOT EXISTS blok_tsdb_silences_ends ON blok_tsdb_silences (ends_at_ms)",
];

/// Version 16 (CLOUD-15): the W3C trace of each run and the spans outside services send over
/// OTLP, so Studio draws one tree across a trace that leaves BLOK and comes back.
const OUTSIDE_SPANS: &[&str] = &[
    "ALTER TABLE blok_trace_runs ADD COLUMN trace_id TEXT",
    "ALTER TABLE blok_trace_runs ADD COLUMN parent_span_id TEXT",
    "CREATE INDEX blok_trace_runs_trace ON blok_trace_runs (trace_id)",
    "CREATE TABLE blok_trace_external_spans (
        trace_id TEXT NOT NULL,
        span_id TEXT NOT NULL,
        parent_span_id TEXT,
        service TEXT NOT NULL,
        name TEXT NOT NULL,
        kind BIGINT NOT NULL,
        start_unix_nano BIGINT NOT NULL,
        end_unix_nano BIGINT NOT NULL,
        status_code BIGINT NOT NULL,
        status_message TEXT,
        attributes_json TEXT NOT NULL,
        received_at_ms BIGINT NOT NULL,
        PRIMARY KEY (trace_id, span_id)
    )",
    // Retention ages them by arrival.
    "CREATE INDEX blok_trace_external_spans_age ON blok_trace_external_spans (received_at_ms)",
];

/// Version 14 (CLOUD-8): append-only streams in partitions, and each consumer group's offset per
/// partition. A partition's head hands out offsets, so appends to one partition commit in offset
/// order; a group's `next_offset` is the first record it has not finished, held by one `owner`
/// at a time (a lease, like a queue claim).
const STREAMS: &[&str] = &[
    "CREATE TABLE blok_streams (
        name TEXT PRIMARY KEY,
        partitions BIGINT NOT NULL,
        created_at_ms BIGINT NOT NULL
    )",
    "CREATE TABLE blok_stream_heads (
        stream TEXT NOT NULL,
        part BIGINT NOT NULL,
        next_offset BIGINT NOT NULL,
        PRIMARY KEY (stream, part)
    )",
    "CREATE TABLE blok_stream_records (
        stream TEXT NOT NULL,
        part BIGINT NOT NULL,
        record_offset BIGINT NOT NULL,
        record_id TEXT NOT NULL,
        record_key TEXT,
        value_json TEXT NOT NULL,
        size_bytes BIGINT NOT NULL,
        appended_at_ms BIGINT NOT NULL,
        PRIMARY KEY (stream, part, record_offset)
    )",
    // An append's id (its step, by default) is appended once, so a replayed step adds nothing.
    "CREATE UNIQUE INDEX blok_stream_records_id ON blok_stream_records (stream, record_id)",
    "CREATE INDEX blok_stream_records_age ON blok_stream_records (stream, appended_at_ms)",
    "CREATE INDEX blok_stream_records_key
        ON blok_stream_records (stream, part, record_key, record_offset)
        WHERE record_key IS NOT NULL",
    "CREATE TABLE blok_stream_offsets (
        stream TEXT NOT NULL,
        grp TEXT NOT NULL,
        part BIGINT NOT NULL,
        next_offset BIGINT NOT NULL,
        owner TEXT,
        lease_until_ms BIGINT,
        attempts BIGINT NOT NULL DEFAULT 0,
        last_error_json TEXT,
        updated_at_ms BIGINT NOT NULL,
        PRIMARY KEY (stream, grp, part)
    )",
];

/// Version 14 on Postgres: an append wakes every replica's stream consumers at commit.
const STREAMS_WAKE: &[&str] = &[
    "CREATE OR REPLACE FUNCTION blok_wake_streams() RETURNS trigger LANGUAGE plpgsql AS $$
     BEGIN PERFORM pg_notify('blok_wake', 'streams'); RETURN NULL; END $$",
    "DROP TRIGGER IF EXISTS blok_stream_records_wake ON blok_stream_records",
    "CREATE TRIGGER blok_stream_records_wake AFTER INSERT ON blok_stream_records
     FOR EACH STATEMENT EXECUTE FUNCTION blok_wake_streams()",
];

/// Version 9 (CLOUD-36): on Postgres, `NOTIFY blok_wake` when a run falls due within a second
/// with no holder (a signal, a suspension whose time is already past) and when jobs are queued,
/// so every replica's workers wake at once instead of at their next poll. `NOTIFY` in a
/// transaction is sent at commit, and Postgres folds identical ones of a transaction into one.
const WAKE_NOTIFY: &[&str] = &[
    "CREATE OR REPLACE FUNCTION blok_wake_runs() RETURNS trigger LANGUAGE plpgsql AS $$
     BEGIN PERFORM pg_notify('blok_wake', 'runs'); RETURN NULL; END $$",
    "CREATE OR REPLACE FUNCTION blok_wake_queue() RETURNS trigger LANGUAGE plpgsql AS $$
     BEGIN PERFORM pg_notify('blok_wake', 'queue'); RETURN NULL; END $$",
    // A database that went back to an older schema (the dispatch table kept) may hold them.
    "DROP TRIGGER IF EXISTS blok_runs_wake ON blok_runs",
    "CREATE TRIGGER blok_runs_wake AFTER INSERT OR UPDATE OF next_at_ms ON blok_runs
     FOR EACH ROW WHEN (NEW.owner IS NULL AND NEW.next_at_ms IS NOT NULL
         AND NEW.status IN ('running', 'waiting')
         AND NEW.next_at_ms <= (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT + 1000)
     EXECUTE FUNCTION blok_wake_runs()",
    "DROP TRIGGER IF EXISTS blok_dispatch_wake ON blok_dispatch",
    "CREATE TRIGGER blok_dispatch_wake AFTER INSERT ON blok_dispatch
     FOR EACH STATEMENT EXECUTE FUNCTION blok_wake_queue()",
];

/// Version 10 (ADR 0051): priority, per-message TTL and attempts, the last error, and the dead
/// letters, all additive, so every `INSERT` written before keeps working. Only a queue whose
/// trigger sets `deadLetter` reads them.
const QUEUE_MODEL_2: &[&str] = &[
    "ALTER TABLE blok_dispatch ADD COLUMN priority BIGINT NOT NULL DEFAULT 0",
    "ALTER TABLE blok_dispatch ADD COLUMN expires_at_ms BIGINT",
    "ALTER TABLE blok_dispatch ADD COLUMN max_attempts BIGINT",
    "ALTER TABLE blok_dispatch ADD COLUMN last_error_json TEXT",
    // The live work a ranked claim reads, highest priority first.
    "CREATE INDEX blok_dispatch_ranked
        ON blok_dispatch (queue, priority DESC, created_at_ms, id)
        WHERE status <> 'completed'",
    "CREATE TABLE blok_dispatch_dead (
        id TEXT PRIMARY KEY,
        queue TEXT NOT NULL,
        payload_json TEXT NOT NULL,
        attempts BIGINT NOT NULL,
        created_at_ms BIGINT NOT NULL,
        priority BIGINT NOT NULL DEFAULT 0,
        max_attempts BIGINT,
        last_error_json TEXT,
        reason TEXT NOT NULL,
        dead_at_ms BIGINT NOT NULL
    )",
    "CREATE INDEX blok_dispatch_dead_queue ON blok_dispatch_dead (queue, dead_at_ms)",
];

/// Version 8: the rows of `lock/acquire@1`, `limit/check@1`, `once/claim@1` and `counter/incr@1`
/// (times in ms since 1970). `owner` is the step that took a lock or a key (`<runId>:<stepKey>`),
/// so that step running again gets it back. Retention deletes rows past `expires_at_ms`.
const CONCURRENCY: &[&str] = &[
    "CREATE TABLE blok_locks (
        lock_key TEXT PRIMARY KEY,
        token TEXT NOT NULL,
        owner TEXT,
        acquired_at_ms BIGINT NOT NULL,
        expires_at_ms BIGINT NOT NULL
    )",
    "CREATE INDEX blok_locks_expiry ON blok_locks (expires_at_ms)",
    "CREATE TABLE blok_limits (
        limit_key TEXT NOT NULL,
        window_start_ms BIGINT NOT NULL,
        hits BIGINT NOT NULL,
        expires_at_ms BIGINT NOT NULL,
        PRIMARY KEY (limit_key, window_start_ms)
    )",
    "CREATE INDEX blok_limits_expiry ON blok_limits (expires_at_ms)",
    "CREATE TABLE blok_once (
        once_key TEXT PRIMARY KEY,
        owner TEXT,
        claimed_at_ms BIGINT NOT NULL,
        expires_at_ms BIGINT
    )",
    "CREATE INDEX blok_once_expiry ON blok_once (expires_at_ms)
        WHERE expires_at_ms IS NOT NULL",
    "CREATE TABLE blok_counters (
        counter_key TEXT NOT NULL,
        window_start_ms BIGINT NOT NULL,
        total BIGINT NOT NULL,
        expires_at_ms BIGINT,
        PRIMARY KEY (counter_key, window_start_ms)
    )",
    "CREATE INDEX blok_counters_expiry ON blok_counters (expires_at_ms)
        WHERE expires_at_ms IS NOT NULL",
];

/// Version 1: the DDL that existed before migrations, all `IF NOT EXISTS`, so a database created
/// by an older blokctl upgrades by recording it.
const INITIAL: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS blok_runs (
        run_id TEXT PRIMARY KEY,
        workflow_id TEXT NOT NULL,
        status TEXT NOT NULL,
        input_json TEXT NOT NULL,
        auth_json TEXT,
        output_json TEXT,
        error_text TEXT,
        wakeup_step_key TEXT,
        wakeup_at_ms BIGINT,
        created_at_ms BIGINT NOT NULL,
        updated_at_ms BIGINT NOT NULL
    )",
    "CREATE INDEX IF NOT EXISTS idx_blok_runs_wakeup
        ON blok_runs (status, wakeup_at_ms)",
    "CREATE TABLE IF NOT EXISTS blok_run_steps (
        run_id TEXT NOT NULL,
        step_key TEXT NOT NULL,
        output_json TEXT NOT NULL,
        PRIMARY KEY (run_id, step_key)
    )",
    "CREATE TABLE IF NOT EXISTS blok_run_undos (
        run_id TEXT NOT NULL,
        seq BIGINT NOT NULL,
        step_key TEXT NOT NULL,
        payload_json TEXT NOT NULL,
        PRIMARY KEY (run_id, seq)
    )",
    "CREATE UNIQUE INDEX IF NOT EXISTS idx_blok_run_undos_step
        ON blok_run_undos (run_id, step_key)",
    "CREATE TABLE IF NOT EXISTS blok_idempotency (
        workflow TEXT NOT NULL,
        step_id TEXT NOT NULL,
        runtime_kind TEXT NOT NULL,
        idem_key TEXT NOT NULL,
        value_json TEXT NOT NULL,
        expires_at_ms BIGINT,
        PRIMARY KEY (workflow, step_id, runtime_kind, idem_key)
    )",
    "CREATE INDEX IF NOT EXISTS idx_blok_idempotency_exp
        ON blok_idempotency (expires_at_ms)",
    "CREATE TABLE IF NOT EXISTS blok_leases (
        scope TEXT NOT NULL,
        lease_key TEXT NOT NULL,
        owner_id TEXT NOT NULL,
        expires_at_ms BIGINT NOT NULL,
        PRIMARY KEY (scope, lease_key, owner_id)
    )",
    "CREATE INDEX IF NOT EXISTS idx_blok_leases_exp
        ON blok_leases (expires_at_ms)",
    "CREATE TABLE IF NOT EXISTS blok_dispatch (
        id TEXT PRIMARY KEY,
        queue TEXT NOT NULL,
        payload_json TEXT NOT NULL,
        status TEXT NOT NULL,
        claimed_by TEXT,
        lease_until_ms BIGINT,
        attempts BIGINT NOT NULL,
        created_at_ms BIGINT NOT NULL
    )",
    "CREATE INDEX IF NOT EXISTS idx_blok_dispatch_queue
        ON blok_dispatch (queue, status, created_at_ms)",
    "CREATE TABLE IF NOT EXISTS blok_trace_runs (
        run_id TEXT PRIMARY KEY,
        workflow_id TEXT NOT NULL,
        ok BIGINT NOT NULL,
        error_code TEXT,
        duration_ms DOUBLE PRECISION NOT NULL,
        started_at_ms BIGINT NOT NULL
    )",
    "CREATE INDEX IF NOT EXISTS idx_blok_trace_runs_wf
        ON blok_trace_runs (workflow_id, started_at_ms)",
    "CREATE INDEX IF NOT EXISTS idx_blok_trace_runs_started
        ON blok_trace_runs (started_at_ms DESC, run_id ASC)",
    "CREATE TABLE IF NOT EXISTS blok_trace_spans (
        run_id TEXT NOT NULL,
        seq BIGINT NOT NULL,
        span_json TEXT NOT NULL,
        recorded_at_ms BIGINT NOT NULL,
        PRIMARY KEY (run_id, seq)
    )",
    "CREATE TABLE IF NOT EXISTS blok_studio_metadata (
        namespace TEXT NOT NULL,
        meta_key TEXT NOT NULL,
        value_json TEXT NOT NULL,
        updated_at_ms BIGINT NOT NULL,
        PRIMARY KEY (namespace, meta_key)
    )",
];
