//! Workflow static check, `OpenAPI` generation, v2 migration, and S10 connection CLI commands.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use blok_domain::{
    BlokError, ErrorCategory, NodeContract, Problem, Workflow, WorkflowShape, check_workflows,
    find_problems, verify_workflows,
};
use blok_engine::{SqlGateway, SqlStatement};
use blok_http::openapi_document;
use blok_store_sql::SqlStore;
use serde_json::Value;

use crate::commands::check::Report;
pub(crate) use crate::commands::engine_loader::{
    SharedWorkers, build_project_engine, project_connections,
};
pub use crate::commands::engine_loader::{
    cmd_run, merge_connections_from_env, merge_connections_from_json, stray_connection_env,
};
pub use crate::commands::marketplace::{
    cmd_add_block, cmd_add_block_with, cmd_blocks_list, cmd_install, cmd_publish, cmd_remove_block,
    cmd_upgrade_block,
};
use crate::project::{
    BlokProjectConfig, ConnectionSecretsFile, IsolationMode, LoadedProject, StoredConnection,
    cli_io, load_project_units, with_system_contracts, write_dynamic_workflow_schema,
};

/// `blokctl check` — statically checks all workflows and writes `.blok/project-workflow.schema.json`.
pub async fn cmd_check(project_dir: &Path) -> Result<String, BlokError> {
    cmd_check_with(project_dir, None).await
}

/// `blokctl check [--db <postgres server>]`: the database `queries/*.sql` are described on.
pub async fn cmd_check_with(project_dir: &Path, db: Option<&str>) -> Result<String, BlokError> {
    if let Some(out) = crate::commands::services::check_services(project_dir, db).await? {
        return Ok(out);
    }
    let Checked {
        loaded,
        report,
        shapes,
        schema,
    } = check_project(project_dir, &[], db).await?;
    if !report.problems.is_empty() {
        let lines: Vec<String> = report.problems.iter().map(Problem::to_string).collect();
        return Err(BlokError::new(
            "workflow_check_failed",
            lines.join("\n") + &report.text,
            "cli.check",
            ErrorCategory::Validation,
        ));
    }
    let note = stale_runs_note(project_dir, &loaded.workflows).await
        + &outside_writes_note(&loaded.workflows);
    Ok(format!(
        "Check OK: {} workflow(s) validated against {} contract(s). Schema written to {}.\n{note}{}",
        shapes.len(),
        loaded.contracts.len(),
        schema.display(),
        report.text
    ))
}

/// A project that loaded, and what the check says of it.
pub(crate) struct Checked {
    pub loaded: LoadedProject,
    pub report: Report,
    pub shapes: BTreeMap<String, WorkflowShape>,
    /// The JSON schema of the project's workflows, just written.
    pub schema: PathBuf,
}

/// Checks the project and writes what comes of it: the workflow schema, the types and the runtime
/// profile. `siblings` are the other services of a project of services. Fails when a file does not
/// read.
pub(crate) async fn check_project(
    project_dir: &Path,
    siblings: &[String],
    db: Option<&str>,
) -> Result<Checked, BlokError> {
    let mut loaded = load_project_units(project_dir)?;
    let mut report = Report::default();
    if !siblings.is_empty() {
        let unknown = crate::commands::services::unknown_calls(project_dir, &loaded, siblings)?;
        let hint = "Name a service of blok.json \"services\".";
        report.errors("unknown-service", hint, unknown);
    }
    let query_problems = query_types_report(project_dir, &mut loaded, db, &mut report).await;
    let contracts = with_system_contracts(&loaded.contracts);
    let (problems, shapes) = find_problems(&loaded.workflows, &contracts);
    let found = crate::commands::empty_rows::first_row_reads(
        &loaded.workflows,
        &contracts,
        &loaded.queries,
        &problems,
    );
    let head = format!(
        "\nEmpty queries: {} warning(s); these queries may return no row, and a field of a row that is not there fails the run. Prove it is there, or set \"expect\" on the step.\n",
        found.len()
    );
    report.findings(false, &head, found);
    report.problems.extend(problems);
    report
        .problems
        .extend(continuous_problems(&loaded, &contracts));
    report
        .problems
        .extend(blok_engine::nodes::check_named_files(
            &loaded.workflows,
            &loaded.queries,
            &loaded.templates,
        ));
    let hint = "Fix the query, or the migration it reads from.";
    report.errors("bad-query", hint, query_problems);
    let schema = write_dynamic_workflow_schema(project_dir, &loaded.contracts)?;
    crate::workflow_types::write_workflow_types_with(project_dir, &contracts, &shapes)?;
    crate::workflow_types::write_page_types(project_dir, &loaded.workflows, &shapes)?;
    crate::node_types::write_polyglot_types(project_dir, &loaded)?;
    project_problems(project_dir, &loaded, &mut report);
    isolation_report(project_dir, &loaded, &mut report)?;
    verify_report(project_dir, &loaded, &mut report);
    prove_report(project_dir, &loaded, &mut report);
    observability_report(project_dir, &mut report);
    crate::commands::family::family_report(project_dir, &loaded, &mut report);
    if let Err(err) = crate::commands::migrate::checked(project_dir) {
        let hint = "Fix the file in migrations/: `dev` and `serve` stop on it.";
        report.errors("bad-migration", hint, vec![err.message]);
    }
    migration_report(project_dir, &mut report).await;
    function_report(project_dir, &mut report);
    page_head_report(project_dir, &loaded, &mut report);
    profile_report(project_dir, &loaded, &mut report)?;
    hidden_tags_report(project_dir, &loaded, &mut report);
    undelivered_report(&loaded, &contracts, &mut report);
    crate::schema_notes::report(&loaded, &mut report);
    Ok(Checked {
        loaded,
        report,
        shapes,
        schema,
    })
}

/// Problems of blok.json, of the packages and of the contracts' effects.
fn project_problems(project_dir: &Path, loaded: &LoadedProject, report: &mut Report) {
    let found = config_problems(project_dir, loaded);
    report.errors("bad-config", "Fix it in blok.json.", found);
    let found = crate::commands::deps::check_problems(project_dir);
    report.errors("packages-differ", "Run `blokctl deps lock`.", found);
    let found = crate::capabilities::undeclared_kv(loaded);
    let hint = "Add \"effects\": [\"kv\"] to the contract.";
    report.errors("undeclared-effect", hint, found);
    let found = crate::commands::workflow_test::test_file_problems(project_dir, loaded);
    report.errors("bad-test", "Fix the workflow's test file.", found);
    if let Ok(project) = BlokProjectConfig::load(project_dir) {
        let found = crate::bun_only::problems(project_dir, &project, loaded);
        let hint = "Add \"runtime.bun\": {} to blok.json runtimes.enabled.";
        report.errors("needs-bun", hint, found);
    }
}

fn warnings(code: &'static str, hint: &str, lines: Vec<String>) -> Vec<Problem> {
    let problem = |line| Problem::new(code, hint, line);
    lines.into_iter().map(problem).collect()
}

/// What is wrong with blok.json `observability.metrics`, `budgets`, `ai`, `rateLimits`, `mcp` and `realtime`.
fn config_problems(project_dir: &Path, loaded: &LoadedProject) -> Vec<String> {
    let Ok(project) = BlokProjectConfig::load(project_dir) else {
        return Vec::new();
    };
    let mut found = crate::commands::obs::app_metrics::problems(
        &project.observability.metrics,
        &loaded.queries,
    );
    let budgets = blok_engine::budget::check_budgets(&project.budgets, &loaded.workflows);
    found.extend(budgets);
    found.extend(project.ai.problems());
    found.extend(blok_domain::limit_problems(&project.rate_limits));
    let contracts = with_system_contracts(&loaded.contracts);
    found.extend(channel_rule_problems(
        &project.realtime.authorize,
        &contracts,
    ));
    found.extend(mcp_problems(&project, &contracts));
    found.extend(project.connections.problems());
    let sockets = project.realtime.socketio.iter();
    found.extend(sockets.flat_map(|io| socketio_problems(io, &contracts)));
    found
}

/// What is wrong with blok.json `mcp`.
fn mcp_problems(
    project: &BlokProjectConfig,
    contracts: &BTreeMap<String, NodeContract>,
) -> Vec<String> {
    let mut found = project.mcp.problems(|name| project.exposes_env(name));
    for (name, server) in project.mcp.all() {
        let Some(verifier) = server.auth.as_ref().and_then(|a| a.verify.as_ref()) else {
            continue;
        };
        let at = name.map_or_else(String::new, |name| format!("servers.{name}: "));
        let node = &verifier.node;
        let why = contracts.get(node).map_or_else(
            || Some("is not a known node".to_owned()),
            |c| blok_domain::unfit_verifier(&blok_domain::NodeShape::from(c), verifier),
        );
        found.extend(why.map(|why| format!("{at}auth.verify: \"{node}\" {why}")));
    }
    let line = |why| format!("blok.json mcp: {why}.");
    found.into_iter().map(line).collect()
}

/// A Socket.IO endpoint (ADR 0066) that cannot be served, or whose nodes do not fit.
fn socketio_problems(
    io: &blok_server::SocketIoConfig,
    contracts: &BTreeMap<String, NodeContract>,
) -> Vec<String> {
    type Unfit<'a> = &'a dyn Fn(&blok_domain::NodeShape) -> Option<String>;
    let why = |node: &String, unfit: Unfit<'_>| {
        contracts.get(node).map_or_else(
            || Some("is not a known node".to_owned()),
            |contract| unfit(&blok_domain::NodeShape::from(contract)),
        )
    };
    let mut found = io.problems();
    for (name, namespace) in &io.namespaces {
        let node = namespace.connect.id().to_owned();
        let asked = blok_domain::SocketAsked {
            ip: namespace.ip,
            query: &namespace.query,
            bound: &namespace.connect.connections(),
        };
        let lets_in = |shape: &_| blok_domain::unfit_socket_connect(shape, &asked);
        if let Some(why) = why(&node, &lets_in) {
            found.push(format!("namespace \"{name}\" connect: \"{node}\" {why}"));
        }
        if let Some(told) = &namespace.disconnect {
            let (node, bound) = (told.id().to_owned(), told.connections());
            let fits = |shape: &_| blok_domain::unfit_socket_disconnect(shape, &bound);
            if let Some(why) = why(&node, &fits) {
                found.push(format!("namespace \"{name}\" disconnect: \"{node}\" {why}"));
            }
        }
        for (event, node) in &namespace.on {
            if let Some(why) = why(node, &blok_domain::unfit_socket_event) {
                found.push(format!(
                    "namespace \"{name}\" on \"{event}\": \"{node}\" {why}"
                ));
            }
        }
    }
    let line = |why| format!("blok.json realtime.socketio {why}.");
    found.into_iter().map(line).collect()
}

/// Channel rules (BLOK-233) that name no node, or one that cannot decide.
fn channel_rule_problems(
    rules: &BTreeMap<String, String>,
    contracts: &BTreeMap<String, NodeContract>,
) -> Vec<String> {
    let why = |node: &String| {
        contracts.get(node).map_or_else(
            || Some("is not a known node".to_owned()),
            |c| blok_domain::unfit_channel_rule(&blok_domain::NodeShape::from(c)),
        )
    };
    rules
        .iter()
        .filter_map(|(prefix, node)| {
            let why = why(node)?;
            Some(format!(
                "blok.json realtime.authorize \"{prefix}\": \"{node}\" {why}."
            ))
        })
        .collect()
}

/// Types `db/query@1` / `db/write@1` rows from the migrated database, checks SQL columns against
/// the database and any declared `step.output` row schema, and writes `.blok/queries.d.ts`
/// (ADR 0046, BLOK-216); a database that could not be migrated is a note, not a problem. Without
/// `--db` a scratch SQLite may not describe what Postgres did: the files then stay (BLOK-402).
async fn query_types_report(
    project_dir: &Path,
    loaded: &mut LoadedProject,
    db: Option<&str>,
    out: &mut Report,
) -> Vec<String> {
    use crate::commands::not_null::unknown_columns;
    use crate::commands::query_types::{
        check_query_steps, describe_project, lost_types, null_json_reads, type_query_steps,
        write_query_types,
    };
    match describe_project(project_dir, &loaded.queries, db).await {
        Ok(report) => {
            let mut problems =
                check_query_steps(project_dir, &loaded.workflows, &report, db.is_some());
            let (unknown, note) = unknown_columns(&loaded.queries, &loaded.workflows, &report);
            problems.extend(unknown);
            out.text.push_str(&note);
            if db.is_some() {
                let contracts = with_system_contracts(&loaded.contracts);
                let workflows = loaded.workflows.clone();
                let found =
                    null_json_reads(workflows, &contracts, &loaded.queries, &report.columns);
                let head = format!(
                    "\nNull JSON: {} warning(s); a jsonb column of these queries has no type of its own and may be null. Prove it is there, or type the column in the step's \"output\".\n",
                    found.len()
                );
                out.findings(false, &head, found);
            }
            type_query_steps(&mut loaded.workflows, &report.columns);
            let lost = match db {
                Some(_) => 0,
                None => lost_types(project_dir, &loaded.queries, &report.columns),
            };
            if lost > 0 {
                out.text.push_str(&kept_types_note(lost));
                return problems;
            }
            if !report.columns.is_empty() {
                let written = write_query_types(project_dir, &report.columns, &loaded.queries);
                problems.extend(written.err().map(|e| e.message));
            }
            problems
        }
        Err(why) => {
            let _ = writeln!(
                out.text,
                "\nQuery types: skipped, the migrations did not apply on a scratch database ({why}); rows stay untyped."
            );
            Vec::new()
        }
    }
}

fn kept_types_note(lost: usize) -> String {
    format!(
        "\nQuery types: .blok/queries.d.ts and .blok/queries.json were left as they are, because \
         SQLite cannot describe {lost} of the queries they type; pass --db <postgres server> to \
         write them again.\n"
    )
}

/// Node isolation (`blok.json` `isolation`): findings are errors under `strict` and warnings under
/// `warn`, the default.
fn isolation_report(
    project_dir: &Path,
    loaded: &LoadedProject,
    report: &mut Report,
) -> Result<(), BlokError> {
    let mode = BlokProjectConfig::load(project_dir)
        .ok()
        .and_then(|p| p.isolation)
        .unwrap_or_default();
    if mode == IsolationMode::Off {
        return Ok(());
    }
    let found = crate::isolation::check_isolation(project_dir, loaded)?;
    let head = format!(
        "\nIsolation: {} warning(s). A node imports only its own folder and what its contract \
         declares in \"uses\"; blok.json \"isolation\": \"strict\" makes these errors.\n",
        found.len()
    );
    let hint = "Declare the module or package in the contract's \"uses\".";
    let found = warnings("isolation", hint, found);
    report.findings(mode == IsolationMode::Strict, &head, found);
    Ok(())
}

/// Workflow verification (ADR 0041, blok.json `verify`): findings a workflow does not accept in
/// `verifyAllow` are errors under `strict`, and warnings under `warn`.
fn verify_report(project_dir: &Path, loaded: &LoadedProject, report: &mut Report) {
    let project = BlokProjectConfig::load(project_dir).ok();
    let mode = project.as_ref().and_then(|p| p.verify).unwrap_or_default();
    if mode == IsolationMode::Off {
        return;
    }
    let allow = project.map(|p| p.verify_allow).unwrap_or_default();
    let contracts = with_system_contracts(&loaded.contracts);
    let found: Vec<Problem> = verify_workflows(&loaded.workflows, &contracts)
        .into_iter()
        .filter(|f| {
            !allow
                .get(&f.workflow)
                .is_some_and(|rules| rules.iter().any(|r| r == f.rule))
        })
        .map(|f| f.problem(&loaded.workflows))
        .collect();
    let head = format!(
        "\nVerify: {} warning(s) on the workflows' paths (ADR 0041). Accept one on purpose in \
         blok.json \"verifyAllow\": {{ \"<workflow id>\": [\"<rule>\"] }}; \"verify\": \"strict\" makes them errors.\n",
        found.len()
    );
    report.findings(mode == IsolationMode::Strict, &head, found);
}

/// Workflows with `continuous` whose passes BLOK would journal (ADR 0083).
fn continuous_problems(
    loaded: &LoadedProject,
    contracts: &BTreeMap<String, NodeContract>,
) -> Vec<Problem> {
    let native = blok_engine::system_contracts();
    let native = native.into_iter().map(|contract| contract.id).collect();
    blok_engine::continuous_problems(&loaded.workflows, contracts, &native)
}

/// The workflows `@blok/auth` ejects for the app to add its sending step to.
const DELIVERIES: [(&str, &str); 2] = [
    ("workflows/auth/deliver-code@1", "code"),
    ("workflows/auth/deliver-link@1", "link"),
];

/// Sign-in codes and links that reach nobody, since their workflow only writes the message
/// (BLOK-766).
fn undelivered_report(
    loaded: &LoadedProject,
    contracts: &BTreeMap<String, NodeContract>,
    report: &mut Report,
) {
    let native = blok_engine::system_contracts();
    let native = native.into_iter().map(|contract| contract.id).collect();
    let idle = blok_engine::idle_workflows(&loaded.workflows, contracts, &native);
    let found: Vec<Problem> = DELIVERIES
        .into_iter()
        .filter(|(id, _)| idle.contains(*id))
        .map(|(id, what)| {
            let line = format!(
                "{id}: no step sends the sign-in {what}, so nobody receives it. Add one after \"message\", such as mail/send-template@2 of @blok/mail."
            );
            let hint = "Add the step that sends the message (docs/guides/social-sign-in.md).";
            let mut problem = Problem::new("not-delivered", hint, line);
            problem.workflow = Some(id.to_owned());
            problem
        })
        .collect();
    let head = format!("\nSign-in messages: {} warning(s).\n", found.len());
    report.findings(false, &head, found);
}

/// Tags no run will ever keep, because they show what the project hides (BLOK-423).
fn hidden_tags_report(project_dir: &Path, loaded: &LoadedProject, report: &mut Report) {
    let redact = BlokProjectConfig::load(project_dir).map(|project| project.redact);
    let redactor = blok_engine::Redactor::new(redact.unwrap_or_default());
    let of =
        |(id, workflow): &(String, Workflow)| blok_engine::hidden_tags(id, workflow, &redactor);
    let found: Vec<Problem> = loaded.workflows.iter().flat_map(of).collect();
    let head = format!("\nTags: {} warning(s) (BLOK-423).\n", found.len());
    report.findings(false, &head, found);
}

/// Writes `.blok/runtime-profile.json` and warns about synchronous routes that call out.
fn profile_report(
    project_dir: &Path,
    loaded: &LoadedProject,
    report: &mut Report,
) -> Result<(), BlokError> {
    let found = crate::commands::runtime_profile::write(project_dir, loaded)?;
    let head = format!(
        "\nRuntime profile: {} warning(s) (.blok/runtime-profile.json).\n",
        found.len()
    );
    let found = found.into_iter().map(|(workflow, line)| {
        let mut problem = Problem::new("slow-route", "Send the answer in pieces.", line);
        problem.workflow = Some(workflow);
        problem.field = Some("trigger.http".to_owned());
        problem
    });
    report.findings(false, &head, found.collect());
    let found = crate::commands::runtime_profile::busy_crons(loaded);
    let head = format!("\nCrons: {} warning(s) (BLOK-557).\n", found.len());
    let found = found.into_iter().map(|(workflow, line)| {
        let hint = "Make its change one commit.";
        let mut problem = Problem::new("busy-cron", hint, line);
        problem.workflow = Some(workflow);
        problem.field = Some("trigger.cron.schedule".to_owned());
        problem
    });
    report.findings(false, &head, found.collect());
    Ok(())
}

/// What the head of `client/index.html` holds and no page gets (BLOK-726).
fn page_head_report(project_dir: &Path, loaded: &LoadedProject, report: &mut Report) {
    let lost = super::page_head::lost(project_dir, &loaded.workflows);
    let head = format!(
        "\nPages: {} warning(s). `dev` and `serve` answer pages with templates/app.html, or a \
         default one, and never with client/index.html.\n",
        lost.len()
    );
    let found = lost.into_iter().map(|tag| {
        let line = format!("client/index.html: {tag} is on no page");
        let hint = "Put it in the <head> of templates/app.html, which also needs <!--blok:head-->, <!--blok:assets--> and <!--blok:app-->.";
        let mut problem = Problem::new("lost-head-tag", hint, line);
        problem.file = Some("client/index.html".to_owned());
        problem
    });
    report.findings(false, &head, found.collect());
}

/// Destructive migrations not applied yet: warnings, or errors under blok.json `"verify": "strict"`.
async fn migration_report(project_dir: &Path, report: &mut Report) {
    let mode = BlokProjectConfig::load(project_dir)
        .ok()
        .and_then(|p| p.verify)
        .unwrap_or_default();
    if mode == IsolationMode::Off {
        return;
    }
    let found = crate::commands::migration_lint::destructive_warnings(project_dir).await;
    let head = format!(
        "\nMigrations: {} warning(s); \"verify\": \"strict\" makes them errors.\n",
        found.len()
    );
    let hint = "Expand first and contract in a later release, or write -- blok:allow-destructive.";
    let found = warnings("destructive-migration", hint, found);
    report.findings(mode == IsolationMode::Strict, &head, found);
}

/// Functions Postgres plans again on every call: a matter of speed, so never an error.
fn function_report(project_dir: &Path, report: &mut Report) {
    let verify = BlokProjectConfig::load(project_dir)
        .ok()
        .and_then(|p| p.verify);
    if verify == Some(IsolationMode::Off) {
        return;
    }
    let (head, found) = crate::commands::sql_function_lint::report(project_dir);
    let found = warnings("slow-function", "Write it in LANGUAGE plpgsql.", found);
    report.findings(false, &head, found);
}

/// Dashboards and alert rules nothing could draw or evaluate (BLOK-450).
fn observability_report(project_dir: &Path, report: &mut Report) {
    let found = crate::commands::observability_files::all(project_dir);
    let head = format!("\nDashboards and alerts: {} warning(s).\n", found.len());
    let hint = "Correct the file; its \"$schema\" says what it takes.";
    let found = warnings("observability-file", hint, found);
    report.findings(false, &head, found);
}

/// Proved nodes (ADR 0043) whose receipt in blok.lock is missing or stale, as warnings.
fn prove_report(project_dir: &Path, loaded: &LoadedProject, report: &mut Report) {
    let found = crate::commands::prove::proof_warnings(project_dir, loaded);
    let head = format!(
        "\nProve: {} warning(s) (ADR 0043); run `blokctl prove`.\n",
        found.len()
    );
    let found = warnings("proof", "Run `blokctl prove`.", found);
    report.findings(false, &head, found);
}

/// A note per step that writes another database (`db/write@1` with a `db` connection): its write
/// commits there before the journal's row commits here, so a crash in between runs it again
/// (CORE-1). `check` prints them, and `serve` does at boot.
pub(crate) fn outside_writes_note(workflows: &[(String, Workflow)]) -> String {
    let mut note = String::new();
    for (id, workflow) in workflows {
        blok_engine::queries::visit(&workflow.steps, &mut |step| {
            if !["db/write@1", "db/touch@1"].contains(&step.node.as_str()) {
                return;
            }
            if let Some(db) = step.connect.get("db") {
                let _ = writeln!(
                    note,
                    "Note: {id} step \"{}\" writes the database of connection \"{db}\", which does not commit \
                     with the run's journal: a crash between the two writes again. Make it safe to repeat (INSERT .. ON CONFLICT DO NOTHING on a key the run gives).",
                    step.name
                );
            }
        });
    }
    note
}

/// Unfinished runs in `.blok/dev.sqlite` whose stored plan differs from the workflows on disk:
/// they finish on the version they started with (ADR 0022). Only the dev database is read:
/// opening a store migrates it, and `check` must never migrate a production database.
async fn stale_runs_note(project_dir: &Path, workflows: &[(String, Workflow)]) -> String {
    let path = project_dir.join(".blok").join("dev.sqlite");
    if !path.is_file() {
        return String::new();
    }
    let Ok(store) = SqlStore::connect(&format!("sqlite://{}", path.display())).await else {
        return String::new();
    };
    let query = SqlStatement {
        sql: "SELECT r.workflow_id AS wf, p.ir_json AS plan FROM blok_runs r
              JOIN blok_workflow_plans p ON p.plan_hash = r.plan_hash
              WHERE r.status IN ('running', 'waiting')"
            .to_owned(),
        params: Vec::new(),
        expect: None,
    };
    let rows = store.run(&[query]).await.map(|mut out| out.remove(0).rows);
    store.close().await;
    let current: BTreeMap<&str, Value> = workflows
        .iter()
        .filter_map(|(id, wf)| Some((id.as_str(), serde_json::to_value(wf).ok()?)))
        .collect();
    let mut stale: BTreeMap<String, usize> = BTreeMap::new();
    for row in rows.unwrap_or_default() {
        let (Some(Value::String(wf)), Some(Value::String(plan))) = (row.get("wf"), row.get("plan"))
        else {
            continue;
        };
        let plan: Value = serde_json::from_str(plan).unwrap_or_default();
        let changed = plan["workflows"].as_object().is_some_and(|planned| {
            planned
                .iter()
                .any(|(id, entry)| current.get(id.as_str()) != Some(&entry["workflow"]))
        });
        if changed {
            *stale.entry(wf.clone()).or_default() += 1;
        }
    }
    let mut note = String::new();
    for (wf, n) in &stale {
        let _ = writeln!(
            note,
            "Note: {n} unfinished run(s) of {wf} started on an earlier version of it or of a \
             workflow it calls; they finish on that version (ADR 0022)."
        );
    }
    note
}

/// `blokctl openapi` — generates `OpenAPI` 3.1 JSON for the project.
pub fn cmd_openapi(project_dir: &Path, out_file: Option<&Path>) -> Result<String, BlokError> {
    let project = BlokProjectConfig::load(project_dir)?;
    let loaded = load_project_units(project_dir)?;
    let (problems, shapes) =
        check_workflows(&loaded.workflows, &with_system_contracts(&loaded.contracts));
    if !problems.is_empty() {
        return Err(BlokError::new(
            "workflow_check_failed",
            problems.join("\n"),
            "cli.openapi",
            ErrorCategory::Validation,
        ));
    }
    let doc = openapi_document(&project.name, &project.version, &loaded.workflows, &shapes);
    let pretty = serde_json::to_string_pretty(&doc)
        .map_err(|e| BlokError::unexpected(e.to_string(), "cli.openapi"))?;
    if let Some(dest) = out_file {
        std::fs::write(dest, format!("{pretty}\n")).map_err(|e| cli_io("write openapi", &e))?;
        return Ok(format!("OpenAPI 3.1 written to {}.\n", dest.display()));
    }
    Ok(format!("{pretty}\n"))
}

/// `blokctl connection add` — records managed S10 secrets outside `process.env`.
pub fn cmd_connection_add(
    project_dir: &Path,
    provider: &str,
    name: &str,
    pairs: &[String],
) -> Result<String, BlokError> {
    let mut fields = BTreeMap::new();
    for pair in pairs {
        let Some((k, v)) = pair.split_once('=') else {
            return Err(BlokError::invalid_input(
                format!("Invalid --field \"{pair}\": expected KEY=VALUE."),
                "cli.conn",
            ));
        };
        fields.insert(k.to_owned(), v.to_owned());
    }
    let mut file = ConnectionSecretsFile::load_or_default(project_dir)?;
    file.connections.insert(
        name.to_owned(),
        StoredConnection {
            provider: provider.to_owned(),
            fields,
        },
    );
    let path = file.save(project_dir)?;
    Ok(format!(
        "Saved connection \"{name}\" (provider: {provider}) in {}.\n",
        path.display()
    ))
}

/// `blokctl connection list` — lists saved connection aliases (never prints secret values!).
pub fn cmd_connection_list(project_dir: &Path) -> Result<String, BlokError> {
    let file = ConnectionSecretsFile::load_or_default(project_dir)?;
    if file.connections.is_empty() {
        return Ok("No managed connections configured.\n".to_owned());
    }
    let mut out = String::from("Managed connections (values hidden):\n");
    for (alias, conn) in &file.connections {
        use std::fmt::Write as _;
        let keys: Vec<&str> = conn.fields.keys().map(String::as_str).collect();
        let _ = writeln!(
            &mut out,
            "  - {alias} (provider: {}, fields: {})",
            conn.provider,
            keys.join(", ")
        );
    }
    Ok(out)
}

/// `blokctl connection seal`: seals the connections under `BLOK_SECRETS_KEY`, else under a key
/// file it makes in `~/.blok/keys/` (BLOK-7).
pub fn cmd_connection_seal(project_dir: &Path) -> Result<String, BlokError> {
    let (file, _) = ConnectionSecretsFile::load_sealed(project_dir)?;
    let home = crate::project::home_dir();
    let env = |name: &str| std::env::var(name).ok();
    let found = crate::sealed::find_key(project_dir, &env, home.as_deref())?;
    let (key, from) = if let Some(key) = found {
        (key, "the key already set".to_owned())
    } else {
        let key = crate::sealed::create_key(project_dir, home.as_deref())?;
        let path = crate::sealed::key_path(project_dir, home.as_deref());
        let at = path.map_or_else(String::new, |p| p.display().to_string());
        let from = format!("a new key in {at} (back it up: without it the file cannot be read)");
        (key, from)
    };
    let path = file.save_with(project_dir, Some(&key))?;
    Ok(format!("Sealed {} with {from}.\n", path.display()))
}

/// `blokctl connection unseal`: writes the connections back as plain JSON.
pub fn cmd_connection_unseal(project_dir: &Path) -> Result<String, BlokError> {
    let (file, sealed) = ConnectionSecretsFile::load_sealed(project_dir)?;
    if !sealed {
        return Ok("The connections file is not sealed.\n".to_owned());
    }
    let path = file.save_with(project_dir, None)?;
    Ok(format!(
        "Wrote {} as plain JSON. Remove the key file or unset BLOK_SECRETS_KEY, or the next save seals it again.\n",
        path.display()
    ))
}

/// `blokctl connection remove <name>` — removes a saved connection alias.
pub fn cmd_connection_remove(project_dir: &Path, name: &str) -> Result<String, BlokError> {
    let mut file = ConnectionSecretsFile::load_or_default(project_dir)?;
    let removed = file.connections.remove(name).is_some();
    file.save(project_dir)?;
    if removed {
        Ok(format!("Removed connection \"{name}\".\n"))
    } else {
        Ok(format!("Connection \"{name}\" not found.\n"))
    }
}
