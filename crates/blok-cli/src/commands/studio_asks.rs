//! The app's side of a Studio in a process of its own (BLOK-453): `serve` says in the database that
//! it is there, answers for the numbers and lines it keeps, and with `--workers` does what Studio
//! asks.

use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use blok_engine::studio_asks::{
    APP_BELIEVED_MS, APP_SAYS_EVERY_MS, ASK_LEASE_MS, AppHere, BY_ALERTS, StudioAsk,
};
use blok_engine::{freeze, rest, wakeups};
use blok_server::studio_api::apart::AskDesk;
use tokio::sync::watch;
use tokio::task::{JoinHandle, JoinSet};

use super::dev::{ServeOptions, ServerParts, worker_id};
use super::queue::now_ms;

/// How many asks one process does at once: people click them.
const AT_ONCE: usize = 8;
/// Postgres says when there is something to do; SQLite has to be asked.
const LOOKS_TOLD: Duration = Duration::from_secs(10);
const LOOKS_UNTOLD: Duration = Duration::from_millis(250);

static ME: LazyLock<String> = LazyLock::new(|| worker_id("blok-app"));

pub(crate) fn me() -> String {
    ME.clone()
}

/// This process, believed to be there until `until_ms`.
pub(crate) fn here_until(workers: bool, until_ms: u64) -> AppHere {
    AppHere {
        instance: ME.clone(),
        workers,
        until_ms,
    }
}

/// Starts it, for a server whose Studio may be elsewhere. It ends after `stop`, once what it does
/// is done.
pub(crate) fn start(
    desk: Option<Arc<AskDesk>>,
    opts: &ServeOptions,
    parts: &ServerParts,
    stop: watch::Receiver<bool>,
) -> Option<JoinHandle<()>> {
    let is_asked = opts.enable_workers || parts.obs.stores().any();
    let every = match (is_asked, parts.stores.sql.is_postgres()) {
        (false, _) => Duration::from_millis(APP_SAYS_EVERY_MS),
        (true, true) => LOOKS_TOLD,
        (true, false) => LOOKS_UNTOLD,
    };
    let desk = Desk {
        asked: desk?,
        workers: opts.enable_workers,
        every,
        said: None,
        doing: JoinSet::new(),
    };
    Some(tokio::spawn(desk.run(stop)))
}

struct Desk {
    asked: Arc<AskDesk>,
    workers: bool,
    every: Duration,
    /// When it last said that it is there.
    said: Option<Instant>,
    doing: JoinSet<()>,
}

impl Desk {
    async fn run(mut self, mut stop: watch::Receiver<bool>) {
        let mut wake = wakeups().studio();
        while !*stop.borrow() {
            let work = freeze().background().await;
            let look = rest().looking(self.look());
            let _ = freeze().unless_lost(look).await;
            drop(work);
            tokio::select! {
                () = rest().pause(self.every) => {},
                Some(_) = self.doing.join_next(), if !self.doing.is_empty() => {},
                Ok(()) = wake.changed() => {},
                _ = stop.changed() => {},
            }
        }
        // First, so Studio asks another process from now on.
        if let Err(err) = self.asked.asks().app_left(&ME).await {
            eprintln!(
                "[blok-studio] Studio was not told of the stop: {}",
                err.message
            );
        }
        while self.doing.join_next().await.is_some() {}
    }

    async fn look(&mut self) {
        let here = here_until(self.workers, now_ms() + APP_BELIEVED_MS);
        let again = Duration::from_millis(APP_SAYS_EVERY_MS);
        if self.said.is_none_or(|said| said.elapsed() >= again) {
            match self.asked.asks().app_is_here(&here).await {
                Ok(()) => self.said = Some(Instant::now()),
                Err(err) => eprintln!("[blok-studio] Studio cannot find this app: {}", err.message),
            }
        }
        while self.doing.len() < AT_ONCE {
            match self.asked.take(&here).await {
                Ok(Some(ask)) => {
                    let work = freeze().work();
                    let is_quiet = ask.who == BY_ALERTS;
                    let answering = answer(Arc::clone(&self.asked), ask, work);
                    if is_quiet {
                        self.doing.spawn(rest().looking(answering));
                    } else {
                        self.doing.spawn(answering);
                    }
                }
                Ok(None) => break,
                Err(err) => {
                    eprintln!("[blok-studio] looking for actions failed: {}", err.message);
                    break;
                }
            }
        }
    }
}

/// Does one ask, and says it is at it until it is done.
async fn answer(desk: Arc<AskDesk>, ask: StudioAsk, _work: blok_engine::Work<'static>) {
    let id = ask.id.clone();
    let keep = async {
        loop {
            tokio::time::sleep(Duration::from_millis(ASK_LEASE_MS / 3)).await;
            if let Err(err) = desk.asks().keep_ask(&id, &ME, now_ms()).await {
                eprintln!(
                    "[blok-studio] an action's lease was not renewed: {}",
                    err.message
                );
            }
        }
    };
    tokio::select! {
        done = desk.answer(&ME, ask) => {
            if let Err(err) = done {
                eprintln!("[blok-studio] an action was not answered: {}", err.message);
            }
        }
        () = keep => {}
    }
}
