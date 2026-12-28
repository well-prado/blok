//! The open sessions of a Studio of many projects, and the projects they look at. All of it is in
//! memory: when the service ends nothing is left, and the page asks for another ticket.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use axum::Router;
use blok_domain::BlokError;
use blok_engine::releases::Releases;
use blok_engine::studio_access::StudioAccess;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::{Semaphore, watch};

use super::lines::PanelLine;
use super::panel::{GitToken, Grant, GrantedGit};
use super::room::Room;
use crate::BlokServer;
use crate::studio_api::access::Caller;

/// More than this many at once is not people looking.
const SESSIONS_MAX: usize = 5_000;
/// As many browsers and projects as one person has open; one more ends their oldest, so nobody
/// fills the service for the others.
const OF_A_PERSON: usize = 20;
const OF_A_PROJECT: usize = 200;
/// Requests of one project that read its database at once; the next ones wait.
const READS: usize = 2;
/// A project somebody used this recently is not closed to make room for another.
const IN_USE_MS: u64 = 60_000;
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
    /// About the memory it takes while it is open, in bytes.
    pub weight: u64,
    /// Where the token of the project's repository is kept, when it has one.
    pub token: Option<Arc<GitToken>>,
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
    /// Each holds what the project's database answered while it writes its own answer.
    pub reads: Arc<Semaphore>,
    used_at_ms: AtomicU64,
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
    fn takes(&self, person: &str, project: &str) -> bool {
        let of = |ids: &Vec<String>| ids.iter().any(|id| id == project);
        self.person == person && self.project_ids.as_ref().is_none_or(of)
    }
}

/// The last ones the panel took out, in their order: two things may happen in one millisecond.
#[derive(Default)]
struct TakenOut {
    count: u64,
    /// Its place in the order, and when.
    last: Vec<(u64, u64, Revoked)>,
}

impl TakenOut {
    fn push(&mut self, who: Revoked, now_ms: u64) {
        self.last
            .retain(|(_, at, _)| now_ms.saturating_sub(*at) < REMEMBERED_MS);
        self.count += 1;
        self.last.push((self.count, now_ms, who));
    }

    /// Whether the panel took out `person` of `project` after the first `seen` ones.
    fn since(&self, seen: u64, person: &str, project: &str) -> bool {
        let mut later = self.last.iter().filter(|(place, ..)| *place > seen);
        later.any(|(_, _, who)| who.takes(person, project))
    }
}

/// Why no session was opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NotOpened {
    /// No room for one more person, or for the project.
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
    revoked: Mutex<TakenOut>,
    failures: Mutex<(u64, BTreeMap<String, u32>)>,
    pub(super) room: Arc<Room>,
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
    pub(super) fn new(opener: Arc<dyn OpensProjects>, room: Arc<Room>) -> Self {
        Self {
            opener,
            open: Shared::default(),
            projects: Shared::default(),
            revoked: Mutex::default(),
            failures: Mutex::default(),
            room,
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
        let git = grant.git.iter().flat_map(GrantedGit::parts);
        let key = hash_of(what.chain(keys).chain(git));
        let seat = {
            let mut projects = hold(&self.projects);
            projects.retain(|_, seat| !is_empty(seat));
            Arc::clone(projects.entry(key).or_default())
        };
        let mut seat = seat.lock().await;
        if let Some(project) = seat.upgrade()
            && project.studio.releases.newest().await? == project.studio.release
        {
            if let (Some(kept), Some(git)) = (&project.studio.token, &grant.git) {
                kept.set(&git.token);
            }
            return Ok(project);
        }
        let opened = tokio::time::timeout(OPENS_WITHIN, self.opener.open(grant)).await;
        let late = |_| BlokError::unexpected("The project's database did not answer.", "studio");
        let studio = opened.map_err(late)??;
        let project = Arc::new(Project {
            router: studio.server.router(),
            studio,
            reads: Arc::new(Semaphore::new(READS)),
            used_at_ms: AtomicU64::new(0),
        });
        *seat = Arc::downgrade(&project);
        Ok(project)
    }

    /// How many times the panel took somebody out until now.
    pub(super) fn taken_out(&self) -> u64 {
        hold(&self.revoked).count
    }

    /// Opens a session kept as `kept`, of a ticket whose trade began when `seen` were taken out.
    pub(super) fn add(
        self: &Arc<Self>,
        kept: String,
        mut session: Session,
        (seen, now_ms): (u64, u64),
    ) -> Result<(), NotOpened> {
        session.ends_at_ms = session.ends_at_ms.min(now_ms + LONGEST_MS);
        let lasts = Duration::from_millis(session.ends_at_ms.saturating_sub(now_ms));
        session.project.used_at_ms.store(now_ms, Ordering::Relaxed);
        // Dropped after the lock, as in `end`.
        let mut crowded = Vec::new();
        {
            let mut open = hold(&self.open);
            // Read under the lock `revoke` takes the open ones with, so a session is seen by one of them.
            if hold(&self.revoked).since(seen, &session.person, &session.project_id) {
                return Err(NotOpened::Revoked);
            }
            crowded.extend(oldest_over(&mut open, OF_A_PERSON, |one| {
                one.person == session.person
            }));
            crowded.extend(oldest_over(&mut open, OF_A_PROJECT, |one| {
                one.project_id == session.project_id
            }));
            let memory = self.room.projects();
            let Some(closed) = make_room(&mut open, &session.project, memory, now_ms) else {
                return Err(NotOpened::Full);
            };
            crowded.extend(closed);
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
            let theirs = open
                .iter()
                .filter(|(_, one)| who.takes(&one.person, &one.project_id));
            let theirs: Vec<String> = theirs.map(|(kept, _)| kept.clone()).collect();
            ended.extend(theirs.iter().filter_map(|kept| open.remove(kept)));
            hold(&self.revoked).push(who, now_ms);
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
        let session = session.filter(|session| now_ms < session.ends_at_ms)?;
        session.project.used_at_ms.store(now_ms, Ordering::Relaxed);
        Some(session)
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

/// Takes out the sessions of the projects used longest ago, until `one` fits in `memory` with the
/// rest; `None` when it does not without closing one in use. Whoever comes back to a closed one gets
/// in with another ticket, which their page asks for by itself.
fn make_room(
    open: &mut BTreeMap<String, Arc<Session>>,
    one: &Arc<Project>,
    memory: Option<u64>,
    now_ms: u64,
) -> Option<Vec<Arc<Session>>> {
    let Some(memory) = memory else {
        return Some(Vec::new());
    };
    let others = open.values().map(|session| &session.project);
    let others = others.filter(|other| !Arc::ptr_eq(other, one));
    let mut others: Vec<(u64, Arc<Project>)> = others
        .map(|other| (other.used_at_ms.load(Ordering::Relaxed), Arc::clone(other)))
        .collect();
    others.sort_by_key(|(used, project)| (*used, Arc::as_ptr(project)));
    others.dedup_by(|(_, a), (_, b)| Arc::ptr_eq(a, b));
    let weights = others
        .iter()
        .map(|(used, other)| (*used, other.studio.weight));
    let close = to_close(weights.collect(), one.studio.weight, memory, now_ms)?;
    let closing = &others[..close];
    let goes = |one: &Session| closing.iter().any(|(_, p)| Arc::ptr_eq(p, &one.project));
    let going: Vec<String> = open
        .iter()
        .filter(|(_, session)| goes(session))
        .map(|(kept, _)| kept.clone())
        .collect();
    Some(going.iter().filter_map(|kept| open.remove(kept)).collect())
}

/// How many of `others`, each with when it was used and its weight, the oldest first, close for one
/// more of `weight`.
fn to_close(others: Vec<(u64, u64)>, weight: u64, memory: u64, now_ms: u64) -> Option<usize> {
    let taken: u64 = others.iter().map(|(_, weight)| weight).sum();
    let mut over = (taken + weight).saturating_sub(memory);
    let mut close = 0;
    for (used, weight) in others {
        if over == 0 {
            break;
        }
        if now_ms.saturating_sub(used) < IN_USE_MS {
            return None;
        }
        over = over.saturating_sub(weight);
        close += 1;
    }
    (over == 0).then_some(close)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ticket_asked_for_after_the_panel_took_somebody_out_opens() {
        let mut out = TakenOut::default();
        let before = out.count;
        let project_ids = Some(vec!["p_shop".to_owned()]);
        let person = "usr_1".to_owned();
        out.push(
            Revoked {
                person,
                project_ids,
            },
            5,
        );
        assert!(out.since(before, "usr_1", "p_shop"));
        assert!(!out.since(before, "usr_1", "p_bank"));
        assert!(!out.since(before, "usr_2", "p_shop"));
        assert!(!out.since(out.count, "usr_1", "p_shop"), "in the same ms");
    }

    #[test]
    fn the_projects_used_longest_ago_make_room() {
        let now = 10 * IN_USE_MS;
        let others = || vec![(0, 40), (IN_USE_MS, 40), (now - 1, 40)];
        let close = |weight, memory| to_close(others(), weight, memory, now);
        assert_eq!(close(40, 160), Some(0));
        assert_eq!(close(41, 160), Some(1));
        assert_eq!(close(80, 160), Some(1));
        assert_eq!(close(81, 160), Some(2));
        assert_eq!(close(121, 160), None, "one is in use");
        assert_eq!(to_close(Vec::new(), 161, 160, now), None, "it never fits");
    }
}
