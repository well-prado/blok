//! What a live route hears of this replica's rooms (ADR 0064).

use std::sync::Arc;

use async_trait::async_trait;
use blok_http::live::{Heard, Listener, LiveHost};
use futures::future::{pending, select_all};
use tokio::sync::broadcast::Receiver;
use tokio::sync::watch;

use super::{RealtimeEvent, RealtimeHub, RoomState};

/// The hub, as the http routes see it.
struct LiveRooms(Arc<RealtimeHub>);

impl LiveHost for LiveRooms {
    fn listen(&self, channels: &[String]) -> Box<dyn Listener> {
        let rooms = channels.iter().map(|channel| self.0.listen(channel));
        Box::new(Ear {
            rooms: rooms.collect(),
            closing: self.0.closing(),
            channels: channels.to_vec(),
            hub: Arc::clone(&self.0),
        })
    }
}

/// One live request's place in its rooms. It is no member: nobody hears it come or go.
struct Ear {
    rooms: Vec<Receiver<RealtimeEvent>>,
    closing: watch::Receiver<bool>,
    channels: Vec<String>,
    hub: Arc<RealtimeHub>,
}

impl Drop for Ear {
    fn drop(&mut self) {
        self.rooms.clear();
        self.hub.prune(&self.channels);
    }
}

#[async_trait]
impl Listener for Ear {
    async fn next(&mut self) -> Heard {
        let Self { rooms, closing, .. } = self;
        loop {
            let spoke = async {
                if rooms.is_empty() {
                    return pending().await;
                }
                let next = rooms.iter_mut().map(|room| Box::pin(room.recv()));
                select_all(next).await.0
            };
            tokio::select! {
                () = closed(closing) => return Heard::Closing,
                // Too many to keep is something heard as well.
                event = spoke => match event {
                    Ok(event) if event.event.starts_with("presence.") => {}
                    _ => break,
                },
            }
        }
        // One look answers for all that was said until now.
        for room in rooms {
            *room = room.resubscribe();
        }
        Heard::Changed
    }
}

/// Ends once the server is stopping.
pub(crate) async fn closed(closing: &mut watch::Receiver<bool>) {
    let _ = closing.wait_for(|closing| *closing).await;
}

impl RealtimeHub {
    /// This replica's rooms, for what listens to them without joining.
    pub fn live_host(self: &Arc<Self>) -> Arc<dyn LiveHost> {
        Arc::new(LiveRooms(Arc::clone(self)))
    }

    /// Hears `channel` without joining it.
    pub(super) fn listen(&self, channel: &str) -> Receiver<RealtimeEvent> {
        super::hears_others();
        self.write_rooms()
            .entry(channel.to_owned())
            .or_insert_with(RoomState::new)
            .tx
            .subscribe()
    }

    /// Forgets those of `channels` nobody is in or listens to.
    pub(super) fn prune(&self, channels: &[String]) {
        let mut rooms = self.write_rooms();
        for channel in channels {
            let empty = |room: &RoomState| room.members.is_empty() && room.tx.receiver_count() == 0;
            if rooms.get(channel).is_some_and(empty) {
                rooms.remove(channel);
            }
        }
    }

    /// Ends every live route, WebSocket and SSE stream of this replica: the server is stopping, and
    /// would wait for them. Their clients connect again, to another replica.
    pub fn close(&self) {
        self.closing.send_replace(true);
    }

    /// Turns true once the server is stopping.
    pub(crate) fn closing(&self) -> watch::Receiver<bool> {
        self.closing.subscribe()
    }
}
