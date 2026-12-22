//! Hop-by-hop headers (RFC 9110 §7.6.1) and the `X-Forwarded-*` set.

use std::net::IpAddr;

use http::header::{
    CONNECTION, HeaderMap, HeaderName, HeaderValue, PROXY_AUTHENTICATE, PROXY_AUTHORIZATION, TE,
    TRAILER, TRANSFER_ENCODING, UPGRADE,
};

const KEEP_ALIVE: HeaderName = HeaderName::from_static("keep-alive");
const PROXY_CONNECTION: HeaderName = HeaderName::from_static("proxy-connection");
const X_FORWARDED_FOR: HeaderName = HeaderName::from_static("x-forwarded-for");
const X_FORWARDED_PROTO: HeaderName = HeaderName::from_static("x-forwarded-proto");
const X_FORWARDED_HOST: HeaderName = HeaderName::from_static("x-forwarded-host");

/// Removes the headers that belong to one connection: the fixed list and any named in `Connection`.
pub(crate) fn strip_hop_by_hop(headers: &mut HeaderMap) {
    let named: Vec<HeaderName> = headers
        .get_all(CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .filter_map(|name| HeaderName::from_bytes(name.trim().as_bytes()).ok())
        .collect();
    for name in named {
        headers.remove(name);
    }
    for name in [
        CONNECTION,
        KEEP_ALIVE,
        PROXY_CONNECTION,
        PROXY_AUTHENTICATE,
        PROXY_AUTHORIZATION,
        TE,
        TRAILER,
        TRANSFER_ENCODING,
        UPGRADE,
    ] {
        headers.remove(name);
    }
}

/// The `Upgrade` value when the request asks to switch protocols (`Connection: upgrade`).
pub(crate) fn upgrade_request(headers: &HeaderMap) -> Option<HeaderValue> {
    let asks = headers
        .get_all(CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|token| token.trim().eq_ignore_ascii_case("upgrade"));
    asks.then(|| headers.get(UPGRADE).cloned()).flatten()
}

/// Puts back `Connection: upgrade` and `Upgrade` after [`strip_hop_by_hop`].
pub(crate) fn restore_upgrade(headers: &mut HeaderMap, upgrade: HeaderValue) {
    headers.insert(CONNECTION, HeaderValue::from_static("upgrade"));
    headers.insert(UPGRADE, upgrade);
}

/// What the router tells the upstream about the original request.
#[derive(Debug)]
pub(crate) struct Forwarded<'a> {
    pub(crate) peer: IpAddr,
    /// The peer is a trusted proxy, so its `X-Forwarded-For` chain is kept and extended.
    pub(crate) trusted: bool,
    /// Every request comes through a proxy that already set them ([`crate::ProxyConfig::behind_proxy`]):
    /// the headers it sent pass as they are, and only missing ones are set.
    pub(crate) keep: bool,
    pub(crate) proto: &'a str,
    pub(crate) host: &'a str,
}

/// Sets `X-Forwarded-For` (the peer, appended to a trusted peer's chain), `-Proto` and `-Host`.
pub(crate) fn set_forwarded(headers: &mut HeaderMap, fwd: &Forwarded<'_>) {
    let chain = fwd
        .trusted
        .then(|| {
            headers
                .get_all(&X_FORWARDED_FOR)
                .iter()
                .filter_map(|v| v.to_str().ok())
                .collect::<Vec<_>>()
                .join(", ")
        })
        .filter(|chain| !chain.is_empty());
    let peer = fwd.peer.to_string();
    let xff = chain.map_or_else(|| peer.clone(), |chain| format!("{chain}, {peer}"));
    for (name, value) in [
        (X_FORWARDED_FOR, xff.as_str()),
        (X_FORWARDED_PROTO, fwd.proto),
        (X_FORWARDED_HOST, fwd.host),
    ] {
        if fwd.keep && headers.contains_key(&name) {
            continue;
        }
        headers.remove(&name);
        if let Ok(value) = HeaderValue::from_str(value) {
            headers.insert(name, value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.append(*name, HeaderValue::from_static(value));
        }
        headers
    }

    #[test]
    fn strips_listed_and_named_headers() {
        let mut headers = map(&[
            ("connection", "keep-alive, x-hop"),
            ("keep-alive", "timeout=5"),
            ("x-hop", "1"),
            ("te", "trailers"),
            ("proxy-authorization", "Basic x"),
            ("x-kept", "1"),
        ]);
        strip_hop_by_hop(&mut headers);
        assert_eq!(headers.len(), 1);
        assert!(headers.contains_key("x-kept"));
    }

    #[test]
    fn detects_upgrade() {
        let ws = map(&[
            ("connection", "keep-alive, Upgrade"),
            ("upgrade", "websocket"),
        ]);
        assert_eq!(
            upgrade_request(&ws),
            Some(HeaderValue::from_static("websocket"))
        );
        assert_eq!(upgrade_request(&map(&[("upgrade", "websocket")])), None);
    }

    #[test]
    fn forwarded_trusts_only_trusted_peers() {
        let peer: IpAddr = [10, 0, 0, 9].into();
        let mut headers = map(&[
            ("x-forwarded-for", "1.2.3.4"),
            ("x-forwarded-proto", "https"),
        ]);
        let mut fwd = Forwarded {
            peer,
            trusted: false,
            keep: false,
            proto: "http",
            host: "a.test",
        };
        set_forwarded(&mut headers, &fwd);
        assert_eq!(headers["x-forwarded-for"], "10.0.0.9");
        assert_eq!(headers["x-forwarded-proto"], "http");
        assert_eq!(headers["x-forwarded-host"], "a.test");
        let mut headers = map(&[("x-forwarded-for", "1.2.3.4")]);
        fwd.trusted = true;
        set_forwarded(&mut headers, &fwd);
        assert_eq!(headers["x-forwarded-for"], "1.2.3.4, 10.0.0.9");
    }

    #[test]
    fn behind_a_proxy_what_it_set_is_kept_and_the_rest_filled_in() {
        let fwd = Forwarded {
            peer: [10, 0, 0, 9].into(),
            trusted: false,
            keep: true,
            proto: "http",
            host: "a.test",
        };
        let mut headers = map(&[
            ("x-forwarded-for", "1.2.3.4"),
            ("x-forwarded-proto", "https"),
        ]);
        set_forwarded(&mut headers, &fwd);
        assert_eq!(headers["x-forwarded-for"], "1.2.3.4");
        assert_eq!(headers["x-forwarded-proto"], "https");
        assert_eq!(headers["x-forwarded-host"], "a.test");
        let mut direct = map(&[]);
        set_forwarded(&mut direct, &fwd);
        assert_eq!(direct["x-forwarded-for"], "10.0.0.9");
    }
}
