//! The channels one connection listens to.

use std::collections::BTreeMap;
use std::sync::Arc;

use futures::StreamExt as _;
use futures::future::{AbortHandle, Abortable, BoxFuture};
use futures::stream::FuturesUnordered;
use tokio::sync::broadcast::Receiver;
use tokio::sync::broadcast::error::RecvError;

use crate::realtime::{RealtimeEvent, RealtimeHub};

/// A namespace's place in a channel.
type Place = (String, String);

/// Every channel of every namespace of one connection. It is no member of them: nobody hears it
/// come or go.
pub(super) struct Rooms {
    hub: Arc<RealtimeHub>,
    /// Each place and the ear that holds it now: one left and joined again has another.
    open: BTreeMap<Place, (u64, AbortHandle)>,
    ears: FuturesUnordered<BoxFuture<'static, Spoken>>,
    next_ear: u64,
}

/// A receiver that forgets its channel, once nobody else is there, when it goes.
struct Ear {
    id: u64,
    place: Place,
    room: Option<Receiver<RealtimeEvent>>,
    hub: Arc<RealtimeHub>,
}

impl Drop for Ear {
    fn drop(&mut self) {
        self.room = None;
        self.hub.prune(std::slice::from_ref(&self.place.1));
    }
}

/// One channel after it spoke, or after it was left (`heard` is none).
struct Spoken {
    ear: Ear,
    heard: Option<Result<RealtimeEvent, RecvError>>,
}

impl Rooms {
    pub(super) fn new(hub: Arc<RealtimeHub>) -> Self {
        Self {
            hub,
            open: BTreeMap::new(),
            ears: FuturesUnordered::new(),
            next_ear: 0,
        }
    }

    /// How many channels `namespace` listens to.
    pub(super) fn count(&self, namespace: &str) -> usize {
        self.open.keys().filter(|(of, _)| of == namespace).count()
    }

    pub(super) fn holds(&self, namespace: &str, channel: &str) -> bool {
        let place = (namespace.to_owned(), channel.to_owned());
        self.open.contains_key(&place)
    }

    pub(super) fn join(&mut self, namespace: &str, channel: &str) {
        if self.holds(namespace, channel) {
            return;
        }
        let place = (namespace.to_owned(), channel.to_owned());
        self.next_ear += 1;
        self.listen(Ear {
            id: self.next_ear,
            place,
            room: Some(self.hub.listen(channel)),
            hub: Arc::clone(&self.hub),
        });
    }

    pub(super) fn leave(&mut self, namespace: &str, channel: &str) {
        let place = (namespace.to_owned(), channel.to_owned());
        if let Some((_, handle)) = self.open.remove(&place) {
            handle.abort();
        }
    }

    pub(super) fn leave_all(&mut self, namespace: &str) {
        self.open.retain(|(of, _), (_, handle)| {
            if of == namespace {
                handle.abort();
            }
            of != namespace
        });
    }

    fn listen(&mut self, mut ear: Ear) {
        let (handle, registration) = AbortHandle::new_pair();
        self.open.insert(ear.place.clone(), (ear.id, handle));
        self.ears.push(Box::pin(async move {
            let heard = match ear.room.as_mut() {
                Some(room) => Abortable::new(room.recv(), registration).await.ok(),
                None => None,
            };
            Spoken { ear, heard }
        }));
    }

    /// The next message of any channel, with the namespace that listens; it never ends. A
    /// connection too slow for a channel loses its oldest messages, as a WebSocket channel does.
    pub(super) async fn next(&mut self) -> (String, RealtimeEvent) {
        loop {
            let Some(Spoken { ear, heard }) = self.ears.next().await else {
                return futures::future::pending().await;
            };
            // It may have spoken just as it was left.
            let held = self.open.get(&ear.place).map(|(id, _)| *id) == Some(ear.id);
            let Some(heard) = heard.filter(|_| held) else {
                continue;
            };
            let namespace = ear.place.0.clone();
            if matches!(heard, Err(RecvError::Closed)) {
                self.open.remove(&ear.place);
                continue;
            }
            self.listen(ear);
            match heard {
                Ok(event) if !event.event.starts_with("presence.") => return (namespace, event),
                _ => {}
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    #[tokio::test]
    async fn a_channel_left_is_silent_and_one_joined_again_speaks_once() {
        let hub = Arc::new(RealtimeHub::new());
        let mut rooms = Rooms::new(Arc::clone(&hub));
        rooms.join("/w", "run:1");
        rooms.join("/w", "run:1");
        rooms.join("/x", "run:1");
        assert_eq!((rooms.count("/w"), rooms.count("/x")), (1, 1));
        assert_eq!(hub.deliver_local("run:1", json!(1)), 2);
        let mut heard = [rooms.next().await.0, rooms.next().await.0];
        heard.sort();
        assert_eq!(heard, ["/w", "/x"]);

        // Spoken, then left before it was read, then joined again: only what comes after is heard.
        rooms.leave_all("/x");
        hub.deliver_local("run:1", json!(2));
        rooms.leave("/w", "run:1");
        rooms.join("/w", "run:1");
        hub.deliver_local("run:1", json!(3));
        assert_eq!(rooms.next().await.1.payload, json!(3));
        let more = tokio::time::timeout(std::time::Duration::from_millis(30), rooms.next()).await;
        assert!(more.is_err());

        // Nobody is left: the hub forgets the channel, whether it was left or the connection went.
        assert_eq!(hub.channels().len(), 1);
        rooms.join("/w", "run:2");
        rooms.leave("/w", "run:2");
        drop(rooms);
        assert_eq!(hub.read_rooms().len(), 0);
    }
}
