//! The open sessions of a Studio of many projects, and the projects they look at. All of it is in
//! memory: when the service ends nothing is left, and the page asks for another ticket.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use axum::Router;
use blok_domain::BlokError;
use blok_engine::releases::Releases;
use blok_engine::studio_access::StudioAccess;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::watch;

use super::lines::PanelLine;
use super::panel::Grant;
use crate::BlokServer;
use crate::studio_api::access::Caller;

/// More than this many at once is not people looking.
const SESSIONS_MAX: usize = 5_000;
/// As many browsers and projects as one person has open; one more ends their oldest, so nobody
/// fills the service for the others.
const OF_A_PERSON: usize = 20;
const OF_A_PROJECT: usize = 200;
/// The requests a page already sent when it brought another ticket still carry the old cookie.
const LET_GO: Duration = Duration::from_secs(5);
/// Whatever the panel says, a session is short: who left the team is out when it ends.
const LONGEST_MS: u64 = 60 * 60_000;
/// Sign-ins an address may fail in each window, so that nobody has the panel try tickets for them.
const TRIES: u32 = 30;
const WINDOW_MS: u64 = 5 * 60_000;
const ADDRESSES_MAX: usize = 10_000;
/// A trade takes ten seconds at most and opening its project twenty: one that began before the panel
/// took somebody out is over by then.
const REMEMBERED_MS: u64 = 60_000;
const OPENS_WITHIN: Duration = Duration::from_secs(20);

/// The Studio of one project, opened from its database.
pub struct ProjectStudio {
    pub server: BlokServer,
    /// Where the project keeps who did what.
    pub record: Arc<dyn StudioAccess>,
    pub releases: Arc<Releases>,
    /// The release it shows; `None` before the first.
    pub release: Option<i64>,
}

impl std::fmt::Debug for ProjectStudio {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProjectStudio")
            .field("release", &self.release)
            .finish_non_exhaustive()
    }
}

/// How a project is opened from what its ticket gave.
#[async_trait::async_trait]
pub trait OpensProjects: Send + Sync {
    async fn open(&self, grant: &Grant) -> Result<ProjectStudio, BlokError>;
    /// A log line the panel kept, as `/logs/search` gives one.
    fn line(&self, line: &PanelLine) -> Value;
}

/// A project somebody looks at. Its connections close with the last session that holds it.
pub(super) struct Project {
    pub router: Router,
    pub studio: ProjectStudio,
}

pub(super) struct Session {
    pub project_id: String,
    pub project: Arc<Project>,
    pub caller: Caller,
    /// Who this is to the panel; a name is not one person's alone.
    pub person: String,
    /// Its live views end once no session holds this: at a sign-out, and when somebody else comes
    /// in on the same browser. The next session of the same person holds it too.
    pub alive: Arc<watch::Sender<()>>,
    /// What the panel gives this person the app's log lines by.
    pub logs: Option<Arc<str>>,
    pub ends_at_ms: u64,
}

/// Whom the panel took out, and of which projects.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Revoked {
    #[serde(rename = "user_id")]
    pub person: String,
    /// `None`: of every one.
    #[serde(default)]
    pub project_ids: Option<Vec<String>>,
}

impl Revoked {
    fn takes(&self, session: &Session) -> bool {
        let of = |ids: &Vec<String>| ids.contains(&session.project_id);
        self.person == session.person && self.project_ids.as_ref().is_none_or(of)
    }
}

/// Why no session was opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NotOpened {
    Full,
    /// The panel took the person out while their ticket was being traded.
    Revoked,
}

type Shared<T> = Mutex<BTreeMap<String, T>>;
/// One at a time: ten people who open a project together open it once.
type Seat = Arc<tokio::sync::Mutex<Weak<Project>>>;

pub(super) struct Sessions {
    pub(super) opener: Arc<dyn OpensProjects>,
    /// By the hash of the session's id with its project's.
    open: Shared<Arc<Session>>,
    projects: Shared<Seat>,
    /// The last ones, with when.
    revoked: Mutex<Vec<(u64, Revoked)>>,
    failures: Mutex<(u64, BTreeMap<String, u32>)>,
}

/// Nothing here is left half written by a panic.
fn hold<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One text for `parts`, which cannot be read back and never collide.
pub(super) fn hash_of<'a>(parts: impl IntoIterator<Item = &'a str>) -> String {
    use std::fmt::Write as _;
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    hash.finalize().iter().fold(String::new(), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    })
}

impl Sessions {
    pub(super) fn new(opener: Arc<dyn OpensProjects>) -> Self {
        Self {
            opener,
            open: Shared::default(),
            projects: Shared::default(),
            revoked: Mutex::default(),
            failures: Mutex::default(),
        }
    }

    /// How long `from` waits after too many tickets that opened nothing.
    pub(super) fn waits(&self, from: &[(String, u32)], now_ms: u64) -> Option<u64> {
        let window = now_ms - now_ms % WINDOW_MS;
        let mut failures = hold(&self.failures);
        if failures.0 != window {
            *failures = (window, BTreeMap::new());
        }
        let is_over =
            |from: &String, share| failures.1.get(from).is_some_and(|n| *n >= TRIES * share);
        let many = from.iter().any(|(from, share)| is_over(from, share));
        many.then(|| window + WINDOW_MS - now_ms)
    }

    pub(super) fn failed(&self, from: &[(String, u32)]) {
        let mut failures = hold(&self.failures);
        for (from, _) in from {
            if failures.1.len() < ADDRESSES_MAX || failures.1.contains_key(from) {
                *failures.1.entry(from.clone()).or_default() += 1;
            }
        }
    }

    /// The project of `grant` as it is published now, opened once for all who look at it.
    pub(super) async fn project(&self, grant: &Grant) -> Result<Arc<Project>, BlokError> {
        let keys = grant.journal_keys.iter().map(String::as_str);
        let app = grant.url.as_deref().unwrap_or_default();
        let what = [
            grant.project.as_str(),
            &grant.name,
            app,
            &grant.database_url,
        ];
        let connections = json!(grant.connections).to_string();
        let what = what.into_iter().chain([connections.as_str()]);
        let key = hash_of(what.chain(keys));
        let seat = {
            let mut projects = hold(&self.projects);
            projects.retain(|_, seat| !is_empty(seat));
            Arc::clone(projects.entry(key).or_default())
        };
        let mut seat = seat.lock().await;
        if let Some(project) = seat.upgrade()
            && project.studio.releases.newest().await? == project.studio.release
        {
            return Ok(project);
        }
        let opened = tokio::time::timeout(OPENS_WITHIN, self.opener.open(grant)).await;
        let late = |_| BlokError::unexpected("The project's database did not answer.", "studio");
        let studio = opened.map_err(late)??;
        let project = Arc::new(Project {
            router: studio.server.router(),
            studio,
        });
        *seat = Arc::downgrade(&project);
        Ok(project)
    }

    /// Opens a session kept as `kept`, of a ticket whose trade began at `asked_ms`.
    pub(super) fn add(
        self: &Arc<Self>,
        kept: String,
        mut session: Session,
        (asked_ms, now_ms): (u64, u64),
    ) -> Result<(), NotOpened> {
        session.ends_at_ms = session.ends_at_ms.min(now_ms + LONGEST_MS);
        let lasts = Duration::from_millis(session.ends_at_ms.saturating_sub(now_ms));
        // Dropped after the lock, as in `end`.
        let mut crowded = Vec::new();
        {
            let mut open = hold(&self.open);
            // Read under the lock `revoke` takes the open ones with, so a session is seen by one of them.
            let mut revoked = hold(&self.revoked).clone().into_iter();
            if revoked.any(|(at, one)| at >= asked_ms && one.takes(&session)) {
                return Err(NotOpened::Revoked);
            }
            crowded.extend(oldest_over(&mut open, OF_A_PERSON, |one| {
                one.person == session.person
            }));
            crowded.extend(oldest_over(&mut open, OF_A_PROJECT, |one| {
                one.project_id == session.project_id
            }));
            if open.len() >= SESSIONS_MAX {
                return Err(NotOpened::Full);
            }
            open.insert(kept.clone(), Arc::new(session));
        }
        self.end_in(lasts, kept);
        Ok(())
    }

    /// Ends the sessions `who` takes, with their live views, and those about to open; how many.
    pub(super) fn revoke(&self, who: Revoked, now_ms: u64) -> usize {
        // Dropped after the lock, as in `end`.
        let mut ended = Vec::new();
        {
            let mut open = hold(&self.open);
            let theirs = open.iter().filter(|(_, one)| who.takes(one));
            let theirs: Vec<String> = theirs.map(|(kept, _)| kept.clone()).collect();
            ended.extend(theirs.iter().filter_map(|kept| open.remove(kept)));
            let mut revoked = hold(&self.revoked);
            revoked.retain(|(at, _)| now_ms.saturating_sub(*at) < REMEMBERED_MS);
            revoked.push((now_ms, who));
        }
        ended.len()
    }

    fn end_in(self: &Arc<Self>, lasts: Duration, kept: String) {
        let sessions = Arc::downgrade(self);
        tokio::spawn(async move {
            tokio::time::sleep(lasts).await;
            if let Some(sessions) = sessions.upgrade() {
                sessions.end(&kept);
            }
        });
    }

    /// Ends the session `was` of a browser that has a new one: at once when it was of somebody else
    /// or could do other things, and otherwise as soon as nothing on its way needs it.
    pub(super) fn replaced(self: &Arc<Self>, was: String, stays: bool) {
        if stays {
            self.end_in(LET_GO, was);
        } else {
            self.end(&was);
        }
    }

    pub(super) fn of(&self, kept: &str, now_ms: u64) -> Option<Arc<Session>> {
        let session = hold(&self.open).get(kept).cloned();
        session.filter(|session| now_ms < session.ends_at_ms)
    }

    pub(super) fn end(&self, kept: &str) {
        // Dropped after the lock: it may close a project.
        let ended = hold(&self.open).remove(kept);
        drop(ended);
    }

    /// Ends every live view, so the process can close.
    pub(super) fn close(&self) {
        for session in hold(&self.open).values() {
            session.project.studio.server.realtime_hub().close();
        }
    }
}

/// Takes out the oldest sessions `of` one person or project, so that with one more there are `most`.
fn oldest_over(
    open: &mut BTreeMap<String, Arc<Session>>,
    most: usize,
    of: impl Fn(&Session) -> bool,
) -> Vec<Arc<Session>> {
    let theirs = open.iter().filter(|(_, one)| of(one));
    let mut theirs: Vec<(u64, String)> = theirs
        .map(|(kept, one)| (one.ends_at_ms, kept.clone()))
        .collect();
    theirs.sort_unstable();
    let over = (theirs.len() + 1).saturating_sub(most);
    let over = theirs.into_iter().take(over);
    over.filter_map(|(_, kept)| open.remove(&kept)).collect()
}

/// Whether nobody holds the project of `seat`, nor is opening it.
fn is_empty(seat: &Seat) -> bool {
    Arc::strong_count(seat) == 1 && seat.try_lock().is_ok_and(|one| one.strong_count() == 0)
}
