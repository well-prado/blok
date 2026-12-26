//! Tests somebody else wrote (`BLOK_TEST_NETWORK=fake`, set by `blokctl mcp`): they reach the fake
//! service of their own file and nothing else that listens on this machine or its network, such as
//! a database, another app or a cloud's metadata.

use std::collections::BTreeMap;
use std::net::IpAddr;

use blok_domain::{BlokError, ErrorCategory};

use super::engine_loader::Outbound;
use super::node_test::NodeTestFile;

/// `fake` keeps a test inside its own file.
pub(crate) const ENV: &str = "BLOK_TEST_NETWORK";
pub(crate) const FAKE: &str = "fake";
/// Ports nobody listens on, which tests use for a service that is down.
const CLOSED_PORTS: [u16; 2] = [1, 9];

/// Where the nodes of `file` may send, and an error when one of its connections leads elsewhere.
pub(crate) fn outbound(file: &NodeTestFile) -> Result<Outbound, BlokError> {
    if std::env::var(ENV).ok().as_deref() != Some(FAKE) {
        return Ok(Outbound::Open);
    }
    let base = file.fake_base.as_deref();
    let cases = file.cases.iter().flat_map(|case| &case.connections);
    for (name, fields) in file.connections.iter().chain(cases) {
        if let Some(place) = leads_inside(fields, base) {
            return Err(BlokError::new(
                "test_reaches_this_machine",
                format!(
                    "The test's connection \"{name}\" names {place}, on this machine or its network. Point it at the file's fake service: {{{{http}}}}, with its answers in \"http\"."
                ),
                "cli.test",
                ErrorCategory::Validation,
            ));
        }
    }
    Ok(Outbound::Fake(file.fake_base.clone()))
}

/// The first field that names a place inside, but for the fake service and a closed port.
fn leads_inside<'a>(fields: &'a BTreeMap<String, String>, base: Option<&str>) -> Option<&'a str> {
    let port = fields.get("port").and_then(|p| p.trim().parse().ok());
    fields.values().map(String::as_str).find(|value| {
        value.split(',').any(|one| match place(one.trim()) {
            Some((host, own)) => {
                let closed = own.or(port).is_some_and(|p| CLOSED_PORTS.contains(&p));
                let fake = base.and_then(place) == Some((host.clone(), own));
                is_inside(&host) && !closed && !fake
            }
            None => false,
        })
    })
}

/// The host and port of `scheme://user@host:port/..`, `host:port` or `host`.
fn place(value: &str) -> Option<(String, Option<u16>)> {
    let rest = value.split_once("://").map_or(value, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#', '\\']).next()?;
    let address = authority.rsplit('@').next()?;
    let (host, port) = match address.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') || host.ends_with(']') => {
            (host, port.parse().ok())
        }
        _ => (address, None),
    };
    let host = host.trim_matches(['[', ']']).trim_end_matches('.');
    (!host.is_empty()).then(|| (host.to_ascii_lowercase(), port))
}

fn is_inside(host: &str) -> bool {
    if host == "localhost" || host.ends_with(".localhost") || host.ends_with(".internal") {
        return true;
    }
    host.parse::<IpAddr>()
        .is_ok_and(blok_server::is_internal_address)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inside(pairs: &[(&str, &str)], base: Option<&str>) -> bool {
        let owned = |(k, v): &(&str, &str)| ((*k).to_owned(), (*v).to_owned());
        leads_inside(&pairs.iter().map(owned).collect(), base).is_some()
    }

    #[test]
    fn a_connection_reaches_its_own_fake_service_and_no_other_on_this_machine() {
        let base = Some("http://127.0.0.1:4100");
        for refused in [
            "http://127.0.0.1:3000",
            "http://localhost/__blok/api",
            "postgres://u:p@10.0.0.5:5432/app",
            "http://169.254.169.254/latest",
            "http://[::1]:3000",
            "broker.example.com:9092,192.168.0.4:9092",
            "127.0.0.1",
            "http://x@localhost.",
        ] {
            assert!(inside(&[("url", refused)], base), "{refused}");
        }
        for allowed in [
            "http://127.0.0.1:4100/v1",
            "http://127.0.0.1:9",
            "redis://127.0.0.1:1",
            "https://api.example.com",
            "sk_test_fake",
            "",
        ] {
            assert!(!inside(&[("url", allowed)], base), "{allowed}");
        }
        assert!(!inside(&[("host", "127.0.0.1"), ("port", "9")], None));
        assert!(inside(&[("host", "127.0.0.1"), ("port", "3306")], None));
    }
}
