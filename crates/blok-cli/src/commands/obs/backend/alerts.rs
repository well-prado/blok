//! The alert loop of `blokctl serve --workers` (CLOUD-16): `alerts/rules.json` evaluated over the
//! metrics stores of every process of the app (BLOK-555), each notification a run of the app's
//! notify workflow. One replica at a time evaluates, the one holding the lease; the alerts are in
//! the project database, so the next holder carries on where it stopped.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use blok_alerting::{
    Alert, AlertManager, AlertStore, QueryEngine, RULES_FILE, RuleSet, RunStarter, Sample, Silence,
    TickReport, WorkflowNotifier, load_rules, rule_errors_to_blok,
};
use blok_domain::{BlokError, ErrorCategory};
use blok_engine::{ConcurrencyLeaseStore, RunJournal, RunLease, RunRecord, RunStatus, rest};
use blok_server::studio_api::fleet::Fleet;
use blok_server::studio_api::fleet_rules::Together;
use blok_server::studio_api::observability::MetricsBackend;
use serde_json::{Value, json};
use tokio::sync::watch;

use super::metrics::{failed, samples_of};
use super::{MetricStore, now_ms};
use crate::commands::dev::Loaded;

/// The longest wait between two passes: how soon an edited rule file or a dead leader is noticed.
const PASS_EVERY: Duration = Duration::from_secs(5);
const LEASE_MS: u64 = 30_000;

/// What the loop works with.
pub struct AlertLoopParts {
    pub project_dir: PathBuf,
    pub metrics: Arc<MetricStore>,
    pub alerts: Arc<dyn AlertStore>,
    pub leases: Arc<dyn ConcurrencyLeaseStore>,
    pub journal: Arc<dyn RunJournal>,
    /// The engine served now: `dev` replaces it on each reload.
    pub loaded: watch::Receiver<Loaded>,
    /// The app's processes, whose numbers the rules are over; `None` when this is the only one
    /// there can be.
    pub fleet: Option<Arc<Fleet>>,
    /// Names this process in the lease.
    pub owner: String,
}

impl std::fmt::Debug for AlertLoopParts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AlertLoopParts")
            .field("project_dir", &self.project_dir)
            .field("owner", &self.owner)
            .finish_non_exhaustive()
    }
}

/// The rules as last read, and the manager while this process holds the lease.
pub struct AlertLoop {
    metrics: Arc<MetricStore>,
    alerts: Arc<dyn AlertStore>,
    leases: Arc<dyn ConcurrencyLeaseStore>,
    notifier: WorkflowNotifier<JournalStarter>,
    owner: String,
    file: PathBuf,
    text: Option<String>,
    rules: RuleSet,
    manager: Option<AlertManager>,
    fleet: Option<Arc<Fleet>>,
    /// Whether the app had other processes when last looked.
    has_others: bool,
    /// The problems of the last pass, said when they change.
    said: Vec<String>,
}

impl std::fmt::Debug for AlertLoop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AlertLoop")
            .field("file", &self.file)
            .field("leader", &self.manager.is_some())
            .finish_non_exhaustive()
    }
}

impl AlertLoop {
    /// Reads the rules; a file that does not load fails the start, as a broken workflow does.
    pub fn new(parts: AlertLoopParts) -> Result<Self, BlokError> {
        let file = parts.project_dir.join(RULES_FILE);
        let text = read(&file)?;
        Ok(Self {
            metrics: parts.metrics,
            alerts: Arc::new(RestfulAlerts::new(parts.alerts)),
            leases: parts.leases,
            notifier: WorkflowNotifier::new(JournalStarter {
                loaded: parts.loaded,
                journal: parts.journal,
            }),
            owner: parts.owner,
            rules: parse(&text)?,
            text: Some(text),
            file,
            manager: None,
            fleet: parts.fleet,
            has_others: false,
            said: Vec::new(),
        })
    }

    /// Evaluates until `shutdown`, then gives the lease to another replica.
    pub fn spawn(mut self, mut shutdown: watch::Receiver<bool>) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            while !*shutdown.borrow() {
                let problems = match self.pass(now_ms()).await {
                    Ok(report) => problems(report),
                    Err(err) => vec![err.message],
                };
                self.say(problems);
                tokio::select! {
                    () = tokio::time::sleep(self.next_in(now_ms())) => {},
                    _ = shutdown.changed() => {},
                }
            }
            let released = self.leases.release("alerting", "evaluator", &self.owner);
            if let Err(err) = released.await {
                eprintln!("[blok] alerts: {}", err.message);
            }
        })
    }

    /// One pass at `at_ms`: nothing without the lease or before the first scrape.
    pub async fn pass(&mut self, at_ms: i64) -> Result<TickReport, BlokError> {
        if !self.metrics.is_open() {
            return Ok(TickReport::default());
        }
        let now = u64::try_from(at_ms).unwrap_or(0);
        // A process that rests is alone on its database: nobody takes the lease it lets run out.
        let leads = rest().is_resting() && self.manager.is_some()
            || rest()
                .looking(self.leases.acquire(
                    "alerting",
                    "evaluator",
                    1,
                    &self.owner,
                    LEASE_MS,
                    now,
                ))
                .await?;
        if !leads {
            self.manager = None;
            return Ok(TickReport::default());
        }
        let reloaded = self.reload().await;
        if self.manager.is_none() {
            self.manager =
                Some(AlertManager::start(self.rules.clone(), self.alerts.as_ref()).await?);
        }
        let numbers = self.numbers(at_ms).await?;
        let Some(manager) = &mut self.manager else {
            return Ok(TickReport::default());
        };
        let engine = OffThread(numbers);
        let mut report = manager
            .tick(at_ms, &engine, self.alerts.as_ref(), &self.notifier)
            .await?;
        if let Err(err) = reloaded {
            report
                .rule_errors
                .push((RULES_FILE.to_owned(), err.message));
        }
        Ok(report)
    }

    /// What the rules due at `at_ms` are over: this process's numbers and, when the app has more
    /// processes, theirs. While the database rests nobody is asked: the question goes through it.
    async fn numbers(&mut self, at_ms: i64) -> Result<Numbers, BlokError> {
        let mut numbers = Numbers {
            own: Arc::clone(&self.metrics),
            all: None,
            missing: None,
        };
        let Some(fleet) = &self.fleet else {
            return Ok(numbers);
        };
        if rest().is_resting() {
            let away = "the app's other processes, which are not asked while its database rests";
            numbers.missing = self.has_others.then(|| away.to_owned());
            return Ok(numbers);
        }
        let due = self.manager.as_ref().map(AlertManager::evaluator);
        let queries: Vec<String> = due
            .map(|e| e.due_exprs(at_ms).into_iter().collect())
            .unwrap_or_default();
        if queries.is_empty() {
            return Ok(numbers);
        }
        let own = Arc::clone(&self.metrics) as Arc<dyn MetricsBackend>;
        let asked = rest().looking(fleet.instants(own, queries, at_ms));
        let all = asked.await?;
        self.has_others = all.is_some();
        if let Some(all) = all.as_ref().filter(|all| !all.missing.is_empty()) {
            let (gone, names) = (all.missing.len(), all.missing.join(", "));
            let missing = format!("{gone} of the app's {} processes ({names})", all.of);
            numbers.missing = Some(missing);
        }
        numbers.all = all;
        Ok(numbers)
    }

    /// Takes an edited rule file; one that does not load leaves the rules as they were.
    async fn reload(&mut self) -> Result<(), BlokError> {
        let text = read(&self.file)?;
        if self.text.as_ref() == Some(&text) {
            return Ok(());
        }
        let rules = parse(&text)?;
        if let Some(manager) = &mut self.manager {
            manager.reload(rules.clone(), self.alerts.as_ref()).await?;
        }
        self.rules = rules;
        self.text = Some(text);
        Ok(())
    }

    fn next_in(&self, at_ms: i64) -> Duration {
        let due = self.manager.as_ref().and_then(|m| m.next_tick_in(at_ms));
        due.and_then(|ms| u64::try_from(ms).ok())
            .map_or(PASS_EVERY, Duration::from_millis)
            .clamp(Duration::from_millis(100), PASS_EVERY)
    }

    fn say(&mut self, problems: Vec<String>) {
        if problems != self.said {
            for problem in &problems {
                eprintln!("[blok] alerts: {problem}");
            }
            self.said = problems;
        }
    }
}

fn problems(report: TickReport) -> Vec<String> {
    let rules = report.rule_errors.into_iter();
    let sent = report.failed.into_iter();
    let asleep = rest().is_resting();
    let missing = report.missing.into_iter().filter(|_| !asleep);
    rules
        .map(|(rule, why)| format!("{rule}: {why}"))
        .chain(missing.map(|who| {
            format!("did not answer: {who}; the rules count the others, and end no alert meanwhile")
        }))
        .chain(sent.map(|(id, why)| format!("notification {id} not delivered: {why}")))
        .collect()
}

fn read(file: &Path) -> Result<String, BlokError> {
    std::fs::read_to_string(file).map_err(|err| crate::project::cli_io(RULES_FILE, &err))
}

fn parse(text: &str) -> Result<RuleSet, BlokError> {
    load_rules(text).map_err(|errors| rule_errors_to_blok(RULES_FILE, &errors))
}

/// The alerts as the loop sees them: what every pass asks is no use of the database, and while the
/// process leaves it alone (ADR 0078) the silences stay as last read. Setting one ends the rest.
struct RestfulAlerts {
    inner: Arc<dyn AlertStore>,
    silences: Mutex<Option<Vec<Silence>>>,
}

impl RestfulAlerts {
    fn new(inner: Arc<dyn AlertStore>) -> Self {
        Self {
            inner,
            silences: Mutex::default(),
        }
    }

    fn kept(&self) -> std::sync::MutexGuard<'_, Option<Vec<Silence>>> {
        self.silences.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[async_trait]
impl AlertStore for RestfulAlerts {
    async fn load_alerts(&self) -> Result<Vec<Alert>, BlokError> {
        self.inner.load_alerts().await
    }

    async fn save_alerts(
        &self,
        upserts: &[Alert],
        removed: &[(String, String)],
    ) -> Result<(), BlokError> {
        self.inner.save_alerts(upserts, removed).await
    }

    async fn list_silences(&self) -> Result<Vec<Silence>, BlokError> {
        let kept = self.kept().clone();
        if let Some(silences) = kept.filter(|_| rest().is_resting()) {
            return Ok(silences);
        }
        let silences = rest().looking(self.inner.list_silences()).await?;
        *self.kept() = Some(silences.clone());
        Ok(silences)
    }

    async fn put_silence(&self, silence: &Silence) -> Result<(), BlokError> {
        self.inner.put_silence(silence).await
    }

    async fn expire_silence(&self, id: &str, at_ms: i64) -> Result<bool, BlokError> {
        self.inner.expire_silence(id, at_ms).await
    }

    async fn delete_expired_silences(&self, before_ms: i64) -> Result<u64, BlokError> {
        if rest().is_resting() {
            return Ok(0);
        }
        let delete = self.inner.delete_expired_silences(before_ms);
        rest().looking(delete).await
    }
}

/// A query reads files: on the server's runtime it runs where it holds no other task up.
struct OffThread(Numbers);

/// The numbers one pass is over.
struct Numbers {
    own: Arc<MetricStore>,
    /// Worked out over every process, when there is more than this one.
    all: Option<Together>,
    missing: Option<String>,
}

impl QueryEngine for Numbers {
    fn instant(&self, expr: &str, at_ms: i64) -> Result<Vec<Sample>, BlokError> {
        match self.all.as_ref().and_then(|all| all.answers.get(expr)) {
            Some(Ok(result)) => samples_of(result.clone()),
            Some(Err(why)) => Err(failed(why)),
            None => self.own.instant(expr, at_ms),
        }
    }

    fn missing(&self) -> Option<&str> {
        self.missing.as_deref()
    }
}

impl QueryEngine for OffThread {
    fn missing(&self) -> Option<&str> {
        self.0.missing()
    }

    fn instant(&self, expr: &str, at_ms: i64) -> Result<Vec<Sample>, BlokError> {
        use tokio::runtime::{Handle, RuntimeFlavor};
        let threads = Handle::try_current().map(|h| h.runtime_flavor());
        if matches!(threads, Ok(RuntimeFlavor::MultiThread)) {
            tokio::task::block_in_place(|| self.0.instant(expr, at_ms))
        } else {
            self.0.instant(expr, at_ms)
        }
    }
}

/// Starts a notification as a durable run any replica's workers may claim. The run id is the
/// notification's, so one delivered twice runs once.
struct JournalStarter {
    loaded: watch::Receiver<Loaded>,
    journal: Arc<dyn RunJournal>,
}

#[async_trait]
impl RunStarter for JournalStarter {
    async fn start_run(&self, workflow: &str, run_id: &str, body: Value) -> Result<(), BlokError> {
        if self.loaded.borrow().engine.workflow(workflow).is_none() {
            return Err(BlokError::new(
                "unknown_workflow",
                format!("the app has no workflow \"{workflow}\""),
                "alerting.notify",
                ErrorCategory::Configuration,
            ));
        }
        let now = u64::try_from(now_ms()).unwrap_or(0);
        let record = RunRecord {
            run_id: run_id.to_owned(),
            workflow_id: workflow.to_owned(),
            plan_hash: None,
            status: RunStatus::Running,
            input: json!({ "body": body }),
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
            created_at_ms: now,
            updated_at_ms: now,
            lease: RunLease {
                next_at_ms: Some(now),
                ..RunLease::default()
            },
            facts: blok_engine::RunFacts::default(),
        };
        self.journal.start_child(&record).await?;
        blok_engine::wakeups().wake_runs();
        Ok(())
    }
}
