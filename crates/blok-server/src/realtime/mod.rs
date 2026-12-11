//! Native `WebSockets`, Server-Sent Events (SSE), and live room presence hub (Ring 4).
//!
//! Provides cross-transport pub/sub broadcasting and automatic RAII presence tracking
//! across WebSocket (`/ws/:channel`), SSE (`/sse/:channel`), and HTTP publish
//! (`/publish/:channel`) endpoints without global singletons.

mod routes;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::broadcast;

pub use routes::{RealtimeRouterConfig, realtime_router};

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

/// Thread-safe, cloneable in-process realtime pub/sub & live presence hub.
#[derive(Debug, Default)]
pub struct RealtimeHub {
    rooms: RwLock<BTreeMap<String, RoomState>>,
    seq: AtomicU64,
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

impl RealtimeHub {
    pub fn new() -> Self {
        Self::default()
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
        let (rx, roster) = {
            let mut rooms = self.write_rooms();
            let room = rooms
                .entry(channel.to_owned())
                .or_insert_with(RoomState::new);
            room.members.insert(client_id.clone(), member.clone());
            let roster: Vec<PresenceMember> = room.members.values().cloned().collect();
            let _ = room.tx.send(RealtimeEvent {
                channel: channel.to_owned(),
                event: "presence.join".to_owned(),
                sender: member.subject.clone(),
                client_id: Some(client_id.clone()),
                ts_ms: now_ms(),
                payload: json!({ "member": member }),
            });
            let rx = room.tx.subscribe();
            (rx, roster)
        };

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
            let _ = tx.send(RealtimeEvent {
                channel: channel.to_owned(),
                event: "presence.update".to_owned(),
                sender: member.subject.clone(),
                client_id: Some(client_id.to_owned()),
                ts_ms: now_ms(),
                payload: json!({ "member": member }),
            });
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
            let _ = tx.send(RealtimeEvent {
                channel: channel.to_owned(),
                event: "presence.leave".to_owned(),
                sender: member.subject.clone(),
                client_id: Some(client_id.to_owned()),
                ts_ms: now_ms(),
                payload: json!({ "member": member }),
            });
        }
    }

    /// Publishes an event to all WebSocket and SSE subscribers currently attached to `channel`.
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
        let Some(tx) = tx else {
            return 0;
        };
        tx.send(RealtimeEvent {
            channel: channel.to_owned(),
            event: event.into(),
            sender: sender.into(),
            client_id,
            ts_ms: now_ms(),
            payload,
        })
        .unwrap_or(0)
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

fn now_ms() -> i64 {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(dur.as_millis()).unwrap_or(i64::MAX)
}
