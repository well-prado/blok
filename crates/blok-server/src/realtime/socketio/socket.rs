//! One Socket.IO connection: its heartbeat, its namespaces and the nodes that answer it.

use std::collections::BTreeMap;
use std::ops::ControlFlow;
use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket};
use blok_domain::BlokError;
use futures::StreamExt as _;
use futures::future::BoxFuture;
use futures::stream::FuturesOrdered;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::time::{Instant, sleep_until, timeout};

use super::packet::{self, Inbound};
use super::rooms::Rooms;
use super::{Caller, ConnectNode, SocketIo, SocketNamespace};
use crate::realtime::access::refuses;
use crate::realtime::live::closed;
use crate::realtime::routes::{MAX_WS_MESSAGE_BYTES, valid_channel};
use crate::realtime::{RealtimeEvent, now_ms};

/// Events of one connection answered at a time; the next is read once one of them is.
const MAX_ASKED: usize = 32;

/// Speaks with one client until either side goes.
pub(super) async fn drive(socket: WebSocket, io: Arc<SocketIo>, caller: Caller) {
    // An open socket would not live through a freeze.
    let _work = blok_engine::freeze().work();
    let mut closing = io.hub.closing();
    let mut line = Line {
        rooms: Rooms::new(Arc::clone(&io.hub)),
        ping_at: Instant::now() + io.beat.every,
        waiting: false,
        spaces: BTreeMap::new(),
        asked: FuturesOrdered::new(),
        socket,
        caller,
        io,
    };
    let mut flow = line.greet().await;
    while flow.is_continue() {
        let expiry = line.next_expiry();
        let wake = tokio::select! {
            () = closed(&mut closing) => Wake::Close,
            Some(answered) = line.asked.next() => Wake::Answered(answered),
            (namespace, event) = line.rooms.next() => Wake::Heard(namespace, event),
            () = sleep_until(line.ping_at) => Wake::Beat,
            () = at(expiry) => Wake::Expired,
            frame = line.socket.recv(), if line.asked.len() < MAX_ASKED => match frame {
                Some(Ok(frame)) => Wake::Frame(frame),
                Some(Err(_)) | None => break,
            },
        };
        flow = line.on(wake).await;
    }
    let _ = line.say(Message::Close(None)).await;
    line.leave_all().await;
}

/// Ends at `when`; never without one.
async fn at(when: Option<Instant>) {
    match when {
        Some(when) => sleep_until(when).await,
        None => futures::future::pending().await,
    }
}

/// `Break` closes the connection.
type Flow = ControlFlow<()>;

enum Wake {
    Close,
    Answered(Answered),
    Heard(String, RealtimeEvent),
    Beat,
    Expired,
    Frame(Message),
}

/// A namespace the client is in.
struct Space {
    session: Value,
    expires: Option<Instant>,
    /// What [`Leaving`](super::gone::Leaving) knows it by, when its namespace asks.
    row: Option<String>,
}

/// A node's answer, applied in the order the client asked.
struct Answered {
    namespace: String,
    asked: Asked,
    outcome: Result<Value, BlokError>,
}

enum Asked {
    Connect,
    Event { name: String, ack: Option<u64> },
}

/// What a `connect` node returned.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Welcome {
    #[serde(default)]
    session: Value,
    join: Option<Vec<String>>,
    expires_at: Option<i64>,
}

/// What an `on` node returned.
#[derive(Deserialize)]
struct Reply {
    join: Option<Vec<String>>,
    leave: Option<Vec<String>>,
    #[serde(default)]
    ack: Value,
}

struct Line {
    socket: WebSocket,
    io: Arc<SocketIo>,
    caller: Caller,
    spaces: BTreeMap<String, Space>,
    rooms: Rooms,
    asked: FuturesOrdered<BoxFuture<'static, Answered>>,
    /// When the client is asked whether it is there or, when `waiting`, given up.
    ping_at: Instant,
    waiting: bool,
}

impl Line {
    async fn greet(&mut self) -> Flow {
        let millis = |time: std::time::Duration| u64::try_from(time.as_millis()).unwrap_or(0);
        let hello = json!({
            "sid": self.io.hub.next_client_id(),
            "upgrades": [],
            "pingInterval": millis(self.io.beat.every),
            "pingTimeout": millis(self.io.beat.answer),
            "maxPayload": MAX_WS_MESSAGE_BYTES,
        });
        self.send(format!("0{hello}")).await
    }

    async fn on(&mut self, wake: Wake) -> Flow {
        match wake {
            Wake::Close | Wake::Frame(Message::Binary(_) | Message::Close(_)) => Flow::Break(()),
            Wake::Answered(answered) => self.answered(answered).await,
            Wake::Heard(namespace, event) => self.pass_on(&namespace, event).await,
            Wake::Beat => self.beat().await,
            Wake::Expired => self.expire().await,
            Wake::Frame(Message::Text(text)) => self.read(&text).await,
            // The WebSocket's own pings are answered by the server.
            Wake::Frame(Message::Ping(_) | Message::Pong(_)) => Flow::Continue(()),
        }
    }

    /// A client that takes nothing for as long as it has to answer a ping is gone.
    async fn say(&mut self, message: Message) -> Flow {
        match timeout(self.io.beat.answer, self.socket.send(message)).await {
            Ok(Ok(())) => Flow::Continue(()),
            Ok(Err(_)) | Err(_) => Flow::Break(()),
        }
    }

    async fn send(&mut self, text: String) -> Flow {
        self.say(Message::Text(text)).await
    }

    /// Asks the client whether it is there. One that did not answer the last time, or is in no
    /// namespace by now, is let go.
    async fn beat(&mut self) -> Flow {
        if self.waiting || (self.spaces.is_empty() && self.asked.is_empty()) {
            return Flow::Break(());
        }
        self.waiting = true;
        self.ping_at = Instant::now() + self.io.beat.answer;
        self.send("2".to_owned()).await
    }

    async fn read(&mut self, text: &str) -> Flow {
        if text == "3" {
            self.waiting = false;
            self.ping_at = Instant::now() + self.io.beat.every;
            return Flow::Continue(());
        }
        let Some((namespace, sent)) = text.strip_prefix('4').and_then(packet::read) else {
            return Flow::Break(());
        };
        match sent {
            Inbound::Connect(auth) => self.connect(namespace, auth).await,
            Inbound::Disconnect => {
                self.leave(&namespace);
                Flow::Continue(())
            }
            Inbound::Event { name, args, ack } => self.event(namespace, name, args, ack).await,
            Inbound::Ack => Flow::Continue(()),
        }
    }

    async fn connect(&mut self, namespace: String, auth: Value) -> Flow {
        let Some(config) = self.io.config.namespaces.get(&namespace) else {
            let refused = packet::refused(&namespace, "Invalid namespace", "invalid_namespace");
            return self.send(refused).await;
        };
        let named = |name: &String| {
            let name = name.to_ascii_lowercase();
            let value = self.caller.headers.get(&name)?.clone();
            Some((name, value))
        };
        let headers: Map<String, Value> = config.headers.iter().filter_map(named).collect();
        let mut input = json!({ "namespace": namespace, "headers": headers, "auth": auth });
        if !config.query.is_empty() {
            let given = |name: &String| {
                let value = self.caller.query.get(name)?;
                Some((name.clone(), Value::from(value.as_str())))
            };
            let query: Map<String, Value> = config.query.iter().filter_map(given).collect();
            input["query"] = json!(query);
        }
        if config.ip {
            // Never left out: a node that allows some addresses must not take "unknown" for "any".
            let Some(ip) = &self.caller.ip else {
                return self.broken(&namespace, "connect", "the caller's address is not known");
            };
            input["ip"] = json!(ip);
        }
        let node = config.connect.clone();
        self.ask(&node, input, namespace, Asked::Connect);
        Flow::Continue(())
    }

    async fn event(
        &mut self,
        namespace: String,
        name: String,
        args: Vec<Value>,
        ack: Option<u64>,
    ) -> Flow {
        // Late, from a namespace that expired or was left.
        let Some(space) = self.spaces.get(&namespace) else {
            return Flow::Continue(());
        };
        let on = self.io.config.namespaces.get(&namespace);
        let Some(node) = on.and_then(|n| n.on.get(&name)).cloned() else {
            let message = format!("No event is called \"{name}\".");
            return self
                .ack_error(&namespace, ack, "unknown_event", &message)
                .await;
        };
        let input = json!({ "namespace": namespace, "event": name, "args": args, "session": space.session });
        let node = ConnectNode::Node(node);
        self.ask(&node, input, namespace, Asked::Event { name, ack });
        Flow::Continue(())
    }

    fn ask(&mut self, node: &ConnectNode, input: Value, namespace: String, asked: Asked) {
        let (node, connect) = (node.id().to_owned(), node.connections());
        let engine = Arc::clone(&self.io.engine);
        self.asked.push_back(Box::pin(async move {
            let outcome = engine.call_guard_with(&node, input, &connect).await;
            Answered {
                namespace,
                asked,
                outcome,
            }
        }));
    }

    async fn answered(&mut self, answered: Answered) -> Flow {
        let Answered {
            namespace,
            asked,
            outcome,
        } = answered;
        match asked {
            Asked::Connect => self.welcome(&namespace, outcome).await,
            Asked::Event { name, ack } => self.reply(&namespace, &name, ack, outcome).await,
        }
    }

    /// Lets the client in, tells it why not, or closes the connection when the node could not
    /// say: the client then comes back by itself, which it does not after a refusal.
    async fn welcome(&mut self, namespace: &str, outcome: Result<Value, BlokError>) -> Flow {
        let welcome = match outcome.map(serde_json::from_value::<Welcome>) {
            Ok(Ok(welcome)) => welcome,
            Ok(Err(err)) => return self.broken(namespace, "connect", &err.to_string()),
            Err(err) if refuses(&err) => {
                let refused = packet::refused(namespace, &err.message, err.code.as_str());
                return self.send(refused).await;
            }
            Err(err) => return self.broken(namespace, "connect", err.code.as_str()),
        };
        let left =
            |at: i64| std::time::Duration::from_millis(u64::try_from(at - now_ms()).unwrap_or(0));
        let sid = self.io.hub.next_client_id();
        let row = match &self.io.leaving {
            Some(leaving) => leaving.opened(&sid, namespace, &welcome.session).await,
            None => Ok(None),
        };
        let row = match row {
            Ok(row) => row,
            Err(err) => return self.broken(namespace, "connect", err.code.as_str()),
        };
        let space = Space {
            session: welcome.session,
            expires: welcome.expires_at.map(|at| Instant::now() + left(at)),
            row,
        };
        // A client that connects twice starts again.
        self.leave(namespace);
        self.spaces.insert(namespace.to_owned(), space);
        self.join(namespace, welcome.join.unwrap_or_default());
        self.send(packet::connected(namespace, &sid)).await
    }

    fn broken(&self, namespace: &str, what: &str, why: &str) -> Flow {
        self.log(namespace, &format!("{what} failed: {why}"));
        Flow::Break(())
    }

    async fn reply(
        &mut self,
        namespace: &str,
        name: &str,
        ack: Option<u64>,
        outcome: Result<Value, BlokError>,
    ) -> Flow {
        // It left while the node was asked.
        if !self.spaces.contains_key(namespace) {
            return Flow::Continue(());
        }
        let reply = match outcome.map(serde_json::from_value::<Reply>) {
            Ok(Ok(reply)) => reply,
            Err(err) if refuses(&err) => {
                return self
                    .ack_error(namespace, ack, err.code.as_str(), &err.message)
                    .await;
            }
            Ok(Err(err)) => return self.lost(namespace, name, ack, &err.to_string()).await,
            Err(err) => return self.lost(namespace, name, ack, err.code.as_str()).await,
        };
        for channel in reply.leave.unwrap_or_default() {
            self.rooms.leave(namespace, &channel);
        }
        self.join(namespace, reply.join.unwrap_or_default());
        match ack {
            Some(id) => self.send(packet::acked(namespace, id, &reply.ack)).await,
            None => Flow::Continue(()),
        }
    }

    /// The node could not answer an event.
    async fn lost(&mut self, namespace: &str, name: &str, ack: Option<u64>, why: &str) -> Flow {
        self.log(namespace, &format!("event \"{name}\" failed: {why}"));
        let message = "The event could not be handled. Try again.";
        self.ack_error(namespace, ack, "unavailable", message).await
    }

    async fn ack_error(
        &mut self,
        namespace: &str,
        ack: Option<u64>,
        code: &str,
        message: &str,
    ) -> Flow {
        let Some(id) = ack else {
            return Flow::Continue(());
        };
        let error = json!({ "error": { "code": code, "message": message } });
        self.send(packet::acked(namespace, id, &error)).await
    }

    fn join(&mut self, namespace: &str, channels: Vec<String>) {
        let config = self.io.config.namespaces.get(namespace);
        let most = config.map_or(0, |c| c.max_channels);
        let allowed = |channel: &str| config.is_some_and(|c| may_join(c, channel));
        let mut left = most.saturating_sub(self.rooms.count(namespace));
        let mut refused = 0_usize;
        for channel in channels {
            if self.rooms.holds(namespace, &channel) {
                continue;
            }
            if left > 0 && allowed(&channel) {
                self.rooms.join(namespace, &channel);
                left -= 1;
            } else {
                refused += 1;
            }
        }
        if refused > 0 {
            let why = format!(
                "{refused} channels not joined: a name must begin with one of \"channels\", and a connection listens to {most} (\"maxChannels\")"
            );
            self.log(namespace, &why);
        }
    }

    async fn pass_on(&mut self, namespace: &str, event: RealtimeEvent) -> Flow {
        let Some(text) = packet::message(namespace, &event.payload) else {
            self.log(
                namespace,
                "a message named after an event the client keeps was not sent",
            );
            return Flow::Continue(());
        };
        self.send(text).await
    }

    /// Forgets a namespace the client is no longer in, and tells its `disconnect` node while the
    /// connection goes on.
    fn leave(&mut self, namespace: &str) {
        self.rooms.leave_all(namespace);
        let Some(space) = self.spaces.remove(namespace) else {
            return;
        };
        let told = told(Arc::clone(&self.io), namespace.to_owned(), space);
        tokio::spawn(async move {
            let _work = blok_engine::freeze().work();
            told.await;
        });
    }

    /// The connection is over: so is every namespace it was in.
    async fn leave_all(self) {
        let Self {
            io, spaces, rooms, ..
        } = self;
        drop(rooms);
        let left = |(namespace, space)| told(Arc::clone(&io), namespace, space);
        futures::future::join_all(spaces.into_iter().map(left)).await;
    }

    fn next_expiry(&self) -> Option<Instant> {
        self.spaces.values().filter_map(|space| space.expires).min()
    }

    async fn expire(&mut self) -> Flow {
        let now = Instant::now();
        let over = |space: &Space| space.expires.is_some_and(|at| at <= now);
        let gone = self.spaces.iter().filter(|(_, space)| over(space));
        let gone: Vec<String> = gone.map(|(namespace, _)| namespace.clone()).collect();
        for namespace in gone {
            self.leave(&namespace);
            if self.send(packet::disconnected(&namespace)).await.is_break() {
                return Flow::Break(());
            }
        }
        Flow::Continue(())
    }

    fn log(&self, namespace: &str, what: &str) {
        let log = self.io.engine.logger();
        log.error(&format!("realtime.socketio {namespace}: {what}"));
    }
}

/// Tells the namespace's `disconnect` node, if it has one, that the client left.
async fn told(io: Arc<SocketIo>, namespace: String, space: Space) {
    if let (Some(leaving), Some(row)) = (&io.leaving, space.row) {
        leaving.left(row, namespace, space.session).await;
    }
}

fn may_join(config: &SocketNamespace, channel: &str) -> bool {
    let known = |prefix: &String| channel.starts_with(prefix.as_str());
    valid_channel(channel) && config.channels.iter().any(known)
}
