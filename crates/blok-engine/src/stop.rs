//! Telling a run that works here that it was asked to stop (BLOK-463). Its watchdog would see that
//! at its next look, a third of a lease later; the store that wrote the request says it at once, in
//! the process that holds the run and, on Postgres, in every replica. A handler gets it as
//! `ctx.signal`, and the next step finds the flag up.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

use tokio::sync::watch;

/// Whether one execution of a run was asked to stop. Once up it stays up.
#[derive(Debug, Clone)]
pub struct StopFlag(Arc<watch::Sender<bool>>);

impl StopFlag {
    #[must_use]
    pub fn new(up: bool) -> Self {
        Self(Arc::new(watch::Sender::new(up)))
    }

    pub fn raise(&self) {
        self.0.send_if_modified(|up| !std::mem::replace(up, true));
    }

    #[must_use]
    pub fn is_up(&self) -> bool {
        *self.0.borrow()
    }

    /// Ends once the flag is up.
    pub async fn raised(&self) {
        // The sender lives in `self`, so the wait cannot end any other way.
        let _ = self.0.subscribe().wait_for(|up| *up).await;
    }
}

/// The runs that work in this process, by id.
#[derive(Debug, Default)]
pub struct Stops(Mutex<HashMap<String, Vec<StopFlag>>>);

static STOPS: LazyLock<Stops> = LazyLock::new(Stops::default);

/// This process's runs: every engine and store of the process shares them.
pub fn stops() -> &'static Stops {
    &STOPS
}

impl Stops {
    /// The run was asked to stop, by whoever wrote that in the journal.
    pub fn raise(&self, run_id: &str) {
        self.held()
            .get(run_id)
            .into_iter()
            .flatten()
            .for_each(StopFlag::raise);
    }

    /// `flag` is raised with the run until the answer is dropped.
    pub(crate) fn hold(&'static self, run_id: &str, flag: &StopFlag) -> HeldStop {
        self.held()
            .entry(run_id.to_owned())
            .or_default()
            .push(flag.clone());
        HeldStop {
            stops: self,
            run_id: run_id.to_owned(),
            flag: flag.clone(),
        }
    }

    fn held(&self) -> MutexGuard<'_, HashMap<String, Vec<StopFlag>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub(crate) struct HeldStop {
    stops: &'static Stops,
    run_id: String,
    flag: StopFlag,
}

impl Drop for HeldStop {
    fn drop(&mut self) {
        let mut held = self.stops.held();
        if let Some(flags) = held.get_mut(&self.run_id) {
            flags.retain(|flag| !Arc::ptr_eq(&flag.0, &self.flag.0));
            if flags.is_empty() {
                held.remove(&self.run_id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{StopFlag, stops};

    #[tokio::test]
    async fn a_run_hears_its_own_stop_while_it_works() {
        let (mine, other) = (StopFlag::new(false), StopFlag::new(false));
        let held = stops().hold("stop_mine", &mine);
        let _other = stops().hold("stop_other", &other);
        stops().raise("stop_mine");
        mine.raised().await;
        assert!(mine.is_up() && !other.is_up());
        drop(held);
        assert!(!stops().held().contains_key("stop_mine"));
        // Nobody works on it here any more.
        stops().raise("stop_mine");
    }
}
