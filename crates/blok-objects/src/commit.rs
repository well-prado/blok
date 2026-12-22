//! Puts the changes of concurrent requests in one transaction.
//!
//! Every commit waits for the disk; under load, the changes that arrive while one transaction
//! commits go together in the next.

use std::sync::Arc;

use tokio::sync::{Mutex, mpsc, oneshot};

use crate::StoreError;
use crate::index::{Change, ObjectIndex, Outcome};

const BATCH: usize = 128;

type Waiting = (Change, oneshot::Sender<Result<Outcome, String>>);

/// Hands changes to the tasks that commit them.
#[derive(Debug, Clone)]
pub struct Committer(mpsc::Sender<Waiting>);

impl Committer {
    pub fn start(index: &Arc<dyn ObjectIndex>) -> Self {
        let (tx, rx) = mpsc::channel(1024);
        let rx = Arc::new(Mutex::new(rx));
        for _ in 0..index.writers().max(1) {
            tokio::spawn(run(Arc::clone(index), Arc::clone(&rx)));
        }
        Self(tx)
    }

    /// Commits `change`; answers once it is durable.
    pub async fn apply(&self, change: Change) -> Result<Outcome, StoreError> {
        let (tx, rx) = oneshot::channel();
        let gone = || StoreError::NoQuorum("the store is stopping".to_owned());
        self.0.send((change, tx)).await.map_err(|_| gone())?;
        rx.await.map_err(|_| gone())?.map_err(StoreError::Replica)
    }
}

async fn run(index: Arc<dyn ObjectIndex>, rx: Arc<Mutex<mpsc::Receiver<Waiting>>>) {
    loop {
        let mut waiting = Vec::new();
        if rx.lock().await.recv_many(&mut waiting, BATCH).await == 0 {
            return;
        }
        let (changes, answers): (Vec<Change>, Vec<_>) = waiting.into_iter().unzip();
        match index.apply(&changes).await {
            Ok(outcomes) => {
                for (answer, outcome) in answers.into_iter().zip(outcomes) {
                    let _ = answer.send(Ok(outcome));
                }
            }
            // One change the database refuses must not fail the others: each goes alone.
            Err(_) => {
                for (change, answer) in changes.into_iter().zip(answers) {
                    let one = index.apply(std::slice::from_ref(&change)).await;
                    let _ = answer.send(match one {
                        Ok(outcomes) => outcomes
                            .first()
                            .copied()
                            .ok_or_else(|| "the index gave no answer".to_owned()),
                        Err(e) => Err(format!("index: {}", e.message)),
                    });
                }
            }
        }
    }
}
