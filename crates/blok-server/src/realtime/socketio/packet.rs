//! The text packets of Socket.IO v5 over Engine.IO v4, as a client that speaks only text sends
//! and reads them: `<type>[<namespace>,][<ack id>][<JSON>]`.

use serde_json::{Value, json};

/// Names the official client keeps for itself: it drops the connection on a packet with one.
const RESERVED: [&str; 6] = [
    "connect",
    "connect_error",
    "disconnect",
    "disconnecting",
    "newListener",
    "removeListener",
];

/// What a client sent to a namespace.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Inbound {
    Connect(Value),
    Disconnect,
    Event {
        name: String,
        args: Vec<Value>,
        ack: Option<u64>,
    },
    /// An answer to an event the server never asks one for.
    Ack,
}

/// Reads a packet; none when it is not one a text-only client sends.
pub(super) fn read(text: &str) -> Option<(String, Inbound)> {
    let kind = text.chars().next()?;
    let mut rest = text.get(1..)?;
    let mut namespace = "/";
    if rest.starts_with('/') {
        (namespace, rest) = rest.split_once(',').unwrap_or((rest, ""));
    }
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let (ack, data) = rest.split_at(digits);
    let data: Value = match data {
        "" => Value::Null,
        text => serde_json::from_str(text).ok()?,
    };
    let what = match kind {
        '0' if ack.is_empty() => Inbound::Connect(data),
        '1' => Inbound::Disconnect,
        '2' => event(ack, data)?,
        '3' => Inbound::Ack,
        _ => return None,
    };
    Some((namespace.to_owned(), what))
}

fn event(ack: &str, data: Value) -> Option<Inbound> {
    let Value::Array(mut args) = data else {
        return None;
    };
    if args.is_empty() {
        return None;
    }
    let Value::String(name) = args.remove(0) else {
        return None;
    };
    let ack = match ack {
        "" => None,
        id => Some(id.parse().ok()?),
    };
    Some(Inbound::Event { name, args, ack })
}

/// The Engine.IO message (`4`) holding a packet of `kind` for `namespace`.
fn write(kind: char, namespace: &str, ack: Option<u64>, data: &str) -> String {
    let to = match namespace {
        "/" => String::new(),
        other => format!("{other},"),
    };
    let ack = ack.map(|id| id.to_string()).unwrap_or_default();
    format!("4{kind}{to}{ack}{data}")
}

pub(super) fn connected(namespace: &str, sid: &str) -> String {
    write('0', namespace, None, &json!({ "sid": sid }).to_string())
}

pub(super) fn disconnected(namespace: &str) -> String {
    write('1', namespace, None, "")
}

pub(super) fn refused(namespace: &str, message: &str, code: &str) -> String {
    let data = json!({ "message": message, "data": { "code": code } });
    write('4', namespace, None, &data.to_string())
}

pub(super) fn acked(namespace: &str, id: u64, answer: &Value) -> String {
    write('3', namespace, Some(id), &json!([answer]).to_string())
}

/// A message of a channel as the event its sockets get: `{ "event": "run:notify", "args": [..] }`
/// is that event, anything else a `message` with the payload. None for a name the client keeps.
pub(super) fn message(namespace: &str, payload: &Value) -> Option<String> {
    let named = payload.get("event").and_then(Value::as_str);
    let mut data = vec![Value::from(named.unwrap_or("message"))];
    match (named, payload.get("args")) {
        (None, _) => data.push(payload.clone()),
        (Some(name), _) if RESERVED.contains(&name) => return None,
        (Some(_), Some(Value::Array(args))) => data.extend(args.iter().cloned()),
        (Some(_), Some(Value::Null) | None) => {}
        (Some(_), Some(one)) => data.push(one.clone()),
    }
    Some(write('2', namespace, None, &Value::from(data).to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_read_as_the_official_encoder_writes_them() {
        let named = |ns: &str, what: Inbound| Some((ns.to_owned(), what));
        assert_eq!(read("0"), named("/", Inbound::Connect(Value::Null)));
        assert_eq!(
            read(r#"0/dev-worker,{"token":"x"}"#),
            named("/dev-worker", Inbound::Connect(json!({ "token": "x" })))
        );
        assert_eq!(read("1/admin,"), named("/admin", Inbound::Disconnect));
        assert_eq!(
            read(r#"2/a,12["run:subscribe",{"id":1},2]"#),
            named(
                "/a",
                Inbound::Event {
                    name: "run:subscribe".to_owned(),
                    args: vec![json!({ "id": 1 }), json!(2)],
                    ack: Some(12),
                }
            )
        );
        assert_eq!(read("3/a,1[]"), named("/a", Inbound::Ack));
        for bad in [
            "",
            "9",
            "é",
            "2",
            "2[]",
            "2[1]",
            "2{}",
            "2[\"a\"",
            "012",
            "51-[\"a\"]",
        ] {
            assert_eq!(read(bad), None, "{bad}");
        }
        let huge = format!("2{}[\"a\"]", "9".repeat(30));
        assert_eq!(read(&huge), None);
    }

    #[test]
    fn a_channel_message_names_its_event_or_is_a_message() {
        let sent = |payload: Value| message("/w", &payload);
        let text = |t: &str| Some(t.to_owned());
        assert_eq!(
            sent(json!({ "event": "run:notify", "args": [{ "v": 1 }] })),
            text(r#"42/w,["run:notify",{"v":1}]"#)
        );
        assert_eq!(sent(json!({ "event": "x" })), text(r#"42/w,["x"]"#));
        assert_eq!(
            sent(json!({ "event": "x", "args": 1 })),
            text(r#"42/w,["x",1]"#)
        );
        assert_eq!(sent(json!({ "a": 1 })), text(r#"42/w,["message",{"a":1}]"#));
        assert_eq!(sent(Value::Null), text(r#"42/w,["message",null]"#));
        assert_eq!(sent(json!({ "event": "disconnect" })), None);
        assert_eq!(message("/", &json!(1)), text(r#"42["message",1]"#));
    }
}
