//! Native `WebSockets`, Server-Sent Events (SSE), and live room presence hub (Ring 4).
//!
//! Provides cross-transport pub/sub broadcasting and automatic RAII presence tracking
//! across WebSocket (`/ws/:channel`), SSE (`/sse/:channel`), and HTTP publish
//! (`/publish/:channel`) endpoints without global singletons.
//!
//! A room lives in the replica that holds its connections. With a [`RealtimeBackplane`]
//! (blok.json `"realtime": { "backplane": "postgres" }`), every event a replica emits is also
//! handed to the backplane, and what other replicas emitted arrives through
//! [`RealtimeHub::receive`], so a message published on one replica reaches the subscribers of
//! every replica. The presence roster (`/presence/:channel`) stays each replica's own; the
//! `presence.*` events reach everyone (BLOK-137).

mod access;
pub(crate) mod live;
mod routes;
mod session;
mod socketio;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{broadcast, watch};

pub use access::ChannelRules;
pub use routes::{RealtimeRouterConfig, realtime_router};
use session::Revoked;
pub(crate) use socketio::{Beat, SocketIo, socketio_router};
pub use socketio::{BoundNode, ConnectNode, SocketIoConfig, SocketNamespace};

const ROOM_BROADCAST_CAPACITY: usize = 256;

/// Active participant inside a realtime channel room.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PresenceMember {
    pub client_id: String,
    pub subject: String,
    pub joined_at_ms: i64,
    pub meta: Value,
}

/// Canonical realtime event envelope delivered to both WebSocket and SSE subscribers.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RealtimeEvent {
    pub channel: String,
    pub event: String,
    pub sender: String,
    pub client_id: Option<String>,
    pub ts_ms: i64,
    pub payload: Value,
}

/// Summary of an active room returned by `GET /__blok/realtime/channels`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ChannelSummary {
    pub channel: String,
    pub members: usize,
    pub subscribers: usize,
}

#[derive(Debug)]
struct RoomState {
    tx: broadcast::Sender<RealtimeEvent>,
    members: BTreeMap<String, PresenceMember>,
}

impl RoomState {
    fn new() -> Self {
        let (tx, _) = broadcast::channel(ROOM_BROADCAST_CAPACITY);
        Self {
            tx,
            members: BTreeMap::new(),
        }
    }
}

/// Carries the events of one replica's rooms to the other replicas (BLOK-137). `send` must
/// not block: it gets the message on the hub's hot path and delivers it in the background, in
/// order. What other replicas sent goes to [`RealtimeHub::receive`].
pub trait RealtimeBackplane: Send + Sync + std::fmt::Debug {
    /// Hands one message (a JSON envelope the hub reads back) to the other replicas.
    fn send(&self, message: String);
}

/// What travels between replicas: the event and the replica that emitted it, so a replica that
/// hears its own message back drops it.
#[derive(Debug, Serialize, Deserialize)]
struct Envelope {
    origin: String,
    event: RealtimeEvent,
}

#[derive(Debug)]
struct Backplane {
    origin: String,
    pipe: Arc<dyn RealtimeBackplane>,
}

/// Thread-safe, cloneable in-process realtime pub/sub & live presence hub.
#[derive(Debug, Default)]
pub struct RealtimeHub {
    rooms: RwLock<BTreeMap<String, RoomState>>,
    seq: AtomicU64,
    backplane: OnceLock<Backplane>,
    /// True once the server is stopping ([`Self::close`]).
    closing: watch::Sender<bool>,
    /// The keys of the tokens revoked from now on ([`blok_engine::REVOKED_CHANNEL`]).
    revoked: Revoked,
}

/// RAII guard that automatically leaves a channel and broadcasts `presence.leave` on drop.
#[derive(Debug)]
pub struct PresenceGuard {
    hub: Arc<RealtimeHub>,
    channel: String,
    client_id: String,
}

impl PresenceGuard {
    pub fn client_id(&self) -> &str {
        &self.client_id
    }
}

impl Drop for PresenceGuard {
    fn drop(&mut self) {
        self.hub.leave(&self.channel, &self.client_id);
    }
}

/// Somebody listens here from now on: a process whose database others use too opens its `LISTEN`s
/// again, or it would miss what they publish (BLOK-682). An open stream is work under way, so no
/// rest starts before it ends.
fn hears_others() {
    if blok_engine::rest().is_shared() {
        blok_engine::rest().wake();
    }
}

impl RealtimeHub {
    pub fn new() -> Self {
        Self::default()
    }

    /// Sends every event this replica emits through `pipe` too. Set once; a second call is
    /// refused (`false`).
    pub fn set_backplane(&self, pipe: Arc<dyn RealtimeBackplane>) -> bool {
        let origin = format!(
            "{}-{}-{:p}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
            self
        );
        self.backplane.set(Backplane { origin, pipe }).is_ok()
    }

    /// Delivers a message another replica sent through the backplane to this replica's
    /// subscribers of its channel. Answers how many got it; a message this replica sent itself,
    /// or one that does not parse, reaches nobody.
    pub fn receive(&self, message: &str) -> usize {
        let Ok(envelope) = serde_json::from_str::<Envelope>(message) else {
            return 0;
        };
        if self
            .backplane
            .get()
            .is_some_and(|b| b.origin == envelope.origin)
        {
            return 0;
        }
        let tx = self
            .read_rooms()
            .get(&envelope.event.channel)
            .map(|r| r.tx.clone());
        tx.map_or(0, |tx| tx.send(envelope.event).unwrap_or(0))
    }

    /// Sends `event` to this replica's subscribers (through `tx`, when the room exists here) and
    /// to the backplane; answers how many local subscribers got it.
    fn emit(&self, tx: Option<&broadcast::Sender<RealtimeEvent>>, event: RealtimeEvent) -> usize {
        if let Some(backplane) = self.backplane.get() {
            let envelope = Envelope {
                origin: backplane.origin.clone(),
                event: event.clone(),
            };
            if let Ok(message) = serde_json::to_string(&envelope) {
                backplane.pipe.send(message);
            }
        }
        tx.map_or(0, |tx| tx.send(event).unwrap_or(0))
    }

    /// Joins `channel`, broadcasts `presence.join`, and returns the member, roster snapshot,
    /// live broadcast receiver, and an RAII [`PresenceGuard`] that cleans up on disconnect.
    pub fn join(
        self: &Arc<Self>,
        channel: &str,
        subject: impl Into<String>,
        meta: Value,
    ) -> (
        PresenceMember,
        Vec<PresenceMember>,
        broadcast::Receiver<RealtimeEvent>,
        PresenceGuard,
    ) {
        let client_id = self.next_client_id();
        let member = PresenceMember {
            client_id: client_id.clone(),
            subject: subject.into(),
            joined_at_ms: now_ms(),
            meta,
        };
        let joined = RealtimeEvent {
            channel: channel.to_owned(),
            event: "presence.join".to_owned(),
            sender: member.subject.clone(),
            client_id: Some(client_id.clone()),
            ts_ms: now_ms(),
            payload: json!({ "member": member }),
        };
        let (rx, roster) = {
            let mut rooms = self.write_rooms();
            let room = rooms
                .entry(channel.to_owned())
                .or_insert_with(RoomState::new);
            room.members.insert(client_id.clone(), member.clone());
            let roster: Vec<PresenceMember> = room.members.values().cloned().collect();
            // Sent before subscribing: the member does not hear its own join.
            let _ = room.tx.send(joined.clone());
            let rx = room.tx.subscribe();
            (rx, roster)
        };
        hears_others();
        self.emit(None, joined);

        let guard = PresenceGuard {
            hub: Arc::clone(self),
            channel: channel.to_owned(),
            client_id,
        };
        (member, roster, rx, guard)
    }

    /// Updates a member's presence metadata (e.g., cursor coordinates or typing state)
    /// and broadcasts `presence.update` to the channel.
    pub fn update_presence(&self, channel: &str, client_id: &str, meta: Value) -> bool {
        let updated = {
            let mut rooms = self.write_rooms();
            rooms.get_mut(channel).and_then(|room| {
                let member = room.members.get_mut(client_id)?;
                member.meta = meta;
                Some((member.clone(), room.tx.clone()))
            })
        };
        if let Some((member, tx)) = updated {
            self.emit(
                Some(&tx),
                RealtimeEvent {
                    channel: channel.to_owned(),
                    event: "presence.update".to_owned(),
                    sender: member.subject.clone(),
                    client_id: Some(client_id.to_owned()),
                    ts_ms: now_ms(),
                    payload: json!({ "member": member }),
                },
            );
            true
        } else {
            false
        }
    }

    /// Removes `client_id` from `channel`, broadcasts `presence.leave`, and prunes empty rooms.
    pub fn leave(&self, channel: &str, client_id: &str) {
        let removed = {
            let mut rooms = self.write_rooms();
            let res = rooms.get_mut(channel).and_then(|room| {
                let member = room.members.remove(client_id)?;
                let tx = room.tx.clone();
                let empty = room.members.is_empty() && room.tx.receiver_count() == 0;
                Some((member, tx, empty))
            });
            if let Some((_, _, true)) = &res {
                rooms.remove(channel);
            }
            res
        };
        if let Some((member, tx, _)) = removed {
            self.emit(
                Some(&tx),
                RealtimeEvent {
                    channel: channel.to_owned(),
                    event: "presence.leave".to_owned(),
                    sender: member.subject.clone(),
                    client_id: Some(client_id.to_owned()),
                    ts_ms: now_ms(),
                    payload: json!({ "member": member }),
                },
            );
        }
    }

    /// Publishes an event to all WebSocket and SSE subscribers currently attached to `channel`
    /// (on every replica, with a backplane); answers how many of this replica's got it.
    pub fn publish(
        &self,
        channel: &str,
        event: impl Into<String>,
        sender: impl Into<String>,
        client_id: Option<String>,
        payload: Value,
    ) -> usize {
        let tx = {
            let rooms = self.read_rooms();
            rooms.get(channel).map(|r| r.tx.clone())
        };
        // Sent to the backplane even with no room here: its subscribers may be on another replica.
        self.emit(
            tx.as_ref(),
            RealtimeEvent {
                channel: channel.to_owned(),
                event: event.into(),
                sender: sender.into(),
                client_id,
                ts_ms: now_ms(),
                payload,
            },
        )
    }

    /// Delivers `payload` as a `message` event to this replica's subscribers of `channel` only,
    /// never through the backplane: `ctx.kv.publish` (ADR 0050) reaches the other replicas
    /// itself. Answers how many got it.
    pub fn deliver_local(&self, channel: &str, payload: Value) -> usize {
        let tx = {
            let rooms = self.read_rooms();
            rooms.get(channel).map(|r| r.tx.clone())
        };
        let event = RealtimeEvent {
            channel: channel.to_owned(),
            event: "message".to_owned(),
            sender: "kv".to_owned(),
            client_id: None,
            ts_ms: now_ms(),
            payload,
        };
        tx.map_or(0, |tx| tx.send(event).unwrap_or(0))
    }

    /// Returns the live presence roster for `channel`.
    pub fn presence(&self, channel: &str) -> Vec<PresenceMember> {
        let rooms = self.read_rooms();
        rooms
            .get(channel)
            .map(|r| r.members.values().cloned().collect())
            .unwrap_or_default()
    }

    /// Lists all active non-empty channels with their member and subscriber counts.
    pub fn channels(&self) -> Vec<ChannelSummary> {
        let rooms = self.read_rooms();
        rooms
            .iter()
            .filter(|(_, r)| !r.members.is_empty() || r.tx.receiver_count() > 0)
            .map(|(ch, r)| ChannelSummary {
                channel: ch.clone(),
                members: r.members.len(),
                subscribers: r.tx.receiver_count(),
            })
            .collect()
    }

    fn next_client_id(&self) -> String {
        let n = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        format!("cli_{}_{n}", now_ms())
    }

    fn read_rooms(&self) -> std::sync::RwLockReadGuard<'_, BTreeMap<String, RoomState>> {
        self.rooms
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn write_rooms(&self) -> std::sync::RwLockWriteGuard<'_, BTreeMap<String, RoomState>> {
        self.rooms
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl blok_engine::KvDeliver for RealtimeHub {
    fn deliver(&self, channel: &str, payload: Value) -> usize {
        // The runs' live news travel the same road, for the Studio and no room of the app.
        if channel == blok_engine::LIVE_CHANNEL {
            blok_engine::live().receive(&payload);
            return 0;
        }
        if channel == blok_engine::REVOKED_CHANNEL {
            return self.revoked.tell(&payload);
        }
        self.deliver_local(channel, payload)
    }
}

fn now_ms() -> i64 {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(dur.as_millis()).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod backplane_tests {
    #![allow(clippy::unwrap_used)]

    use std::sync::{Arc, Mutex, Weak};

    use serde_json::json;

    use super::{RealtimeBackplane, RealtimeHub};

    /// Every hub on it hears every message, its sender included, as `LISTEN/NOTIFY` does.
    #[derive(Debug, Default)]
    struct Bus(Mutex<Vec<Weak<RealtimeHub>>>);

    #[derive(Debug)]
    struct Pipe(Arc<Bus>);

    impl RealtimeBackplane for Pipe {
        fn send(&self, message: String) {
            let hubs: Vec<_> = self.0.0.lock().unwrap().clone();
            for hub in hubs.iter().filter_map(Weak::upgrade) {
                hub.receive(&message);
            }
        }
    }

    fn replica(bus: &Arc<Bus>) -> Arc<RealtimeHub> {
        let hub = Arc::new(RealtimeHub::new());
        assert!(hub.set_backplane(Arc::new(Pipe(Arc::clone(bus)))));
        bus.0.lock().unwrap().push(Arc::downgrade(&hub));
        hub
    }

    #[tokio::test]
    async fn a_message_published_on_one_replica_reaches_the_other_once() {
        let bus = Arc::new(Bus::default());
        let (a, b) = (replica(&bus), replica(&bus));
        let (_, _, mut on_a, _guard_a) = a.join("room", "ana", json!({}));
        let (_, _, mut on_b, _guard_b) = b.join("room", "bia", json!({}));
        let joined = on_a.recv().await.unwrap();
        assert_eq!(
            (joined.event.as_str(), joined.sender.as_str()),
            ("presence.join", "bia")
        );
        assert!(
            on_b.try_recv().is_err(),
            "a member does not hear its own join"
        );

        assert_eq!(a.publish("room", "chat", "ana", None, json!({ "n": 1 })), 1);
        let got = on_b.recv().await.unwrap();
        assert_eq!(
            (got.event.as_str(), got.payload["n"].as_i64()),
            ("chat", Some(1))
        );
        let own = on_a.recv().await.unwrap();
        assert_eq!(own.event, "chat");
        assert!(
            on_a.try_recv().is_err(),
            "a replica hears its own message once"
        );
        assert!(on_b.try_recv().is_err());

        // A channel with no room on the publishing replica still reaches the others.
        let (_, _, mut only_b, _guard) = b.join("solo", "bia", json!({}));
        assert_eq!(a.publish("solo", "ping", "ana", None, json!(null)), 0);
        assert_eq!(only_b.recv().await.unwrap().event, "ping");
        assert!(!a.set_backplane(Arc::new(Pipe(Arc::clone(&bus)))));
        assert_eq!(a.receive("not json"), 0);
    }

    #[tokio::test]
    async fn a_kv_publish_reaches_this_replica_only() {
        let bus = Arc::new(Bus::default());
        let (a, b) = (replica(&bus), replica(&bus));
        let (_, _, mut on_a, _guard_a) = a.join("room", "ana", json!({}));
        let (_, _, mut on_b, _guard_b) = b.join("room", "bia", json!({}));
        let _ = on_a.recv().await.unwrap();
        assert_eq!(a.deliver_local("room", json!({ "n": 2 })), 1);
        let got = on_a.recv().await.unwrap();
        assert_eq!((got.event.as_str(), got.sender.as_str()), ("message", "kv"));
        assert!(
            on_b.try_recv().is_err(),
            "the store crosses replicas itself"
        );
    }
}
