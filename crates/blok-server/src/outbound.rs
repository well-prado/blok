//! The outbound guard of `http/request@1` under `blokctl serve`: a step's URL often comes from a
//! caller (a webhook endpoint, an avatar URL), so the server refuses to send to its own network
//! (loopback, private ranges, link-local and the cloud metadata services on it) unless the host
//! is one the project names as a service (`blok.json` `services`, `BLOK_SERVICE_*_URL`).
//!
//! Names are checked on the addresses DNS gives (so a name that resolves to `127.0.0.1` is
//! refused too, and the connection goes to the address checked), IP literals before the request
//! leaves, and every redirect hop again.

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};

/// Hosts a guarded client may reach whatever they resolve to: the project's own services.
#[derive(Debug, Clone, Default)]
pub struct OutboundGuard {
    trusted: Arc<BTreeSet<String>>,
    /// One more it lets through, on this port only.
    one: Option<(String, u16)>,
}

impl OutboundGuard {
    /// A guard that lets through the host of each URL in `service_urls`.
    pub fn trusting<I, S>(service_urls: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let trusted = service_urls
            .into_iter()
            .filter_map(|u| reqwest::Url::parse(u.as_ref()).ok())
            .filter_map(|u| u.host_str().map(normal_host))
            .collect();
        Self {
            trusted: Arc::new(trusted),
            one: None,
        }
    }

    /// This guard, which also lets `base_url` through on its own port: a test's fake service, and
    /// nothing else that listens beside it.
    #[must_use]
    pub fn and_only(mut self, base_url: &str) -> Self {
        self.one = reqwest::Url::parse(base_url)
            .ok()
            .and_then(|u| Some((normal_host(u.host_str()?), u.port_or_known_default()?)));
        self
    }

    fn is_the_one(&self, url: &reqwest::Url) -> bool {
        let place = url
            .host_str()
            .map(normal_host)
            .zip(url.port_or_known_default());
        place.is_some() && place == self.one
    }

    fn trusts(&self, host: &str) -> bool {
        self.trusted.contains(&normal_host(host))
    }

    /// `client`, which then reaches no internal address that DNS answers. Before each request,
    /// [`Self::refuses`] looks at what no DNS does.
    pub fn over(&self, client: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
        client.dns_resolver(Arc::new(GuardedResolver {
            guard: self.clone(),
        }))
    }

    /// Why nothing goes to `url` from a client of [`Self::over`].
    pub async fn refuses(&self, url: &reqwest::Url) -> Option<String> {
        let proxied = crate::http_client::proxy_configured(|name| std::env::var(name).ok());
        self.refuse(url, proxied).await
    }

    /// Why `url` is refused: as written, and, behind a proxy, as DNS answers it here (the proxy
    /// would resolve it out of the guard's sight).
    pub(crate) async fn refuse(&self, url: &reqwest::Url, proxied: bool) -> Option<String> {
        if let Some(why) = self.refuse_url(url) {
            return Some(why);
        }
        if proxied {
            return self.refuse_by_dns(url).await;
        }
        None
    }

    /// Why `url` may not be sent to, when its host is an internal IP literal nobody trusted.
    pub fn refuse_url(&self, url: &reqwest::Url) -> Option<String> {
        let host = url.host_str()?;
        if self.trusts(host) || self.is_the_one(url) {
            return None;
        }
        let ip: IpAddr = host.trim_matches(['[', ']']).parse().ok()?;
        is_internal(ip).then(|| refusal(host))
    }

    /// Why `url` may not be sent to when its host name resolves, here, to an internal address
    /// (any of them). For a call through a proxy, which resolves the name itself (BLOK-175): a
    /// name this server cannot resolve is left to the proxy, which sits outside its network.
    pub async fn refuse_by_dns(&self, url: &reqwest::Url) -> Option<String> {
        let host = url.host_str()?;
        if self.trusts(host) || host.trim_matches(['[', ']']).parse::<IpAddr>().is_ok() {
            return None;
        }
        let found = tokio::net::lookup_host((host, 0)).await.ok()?;
        found
            .into_iter()
            .any(|a| is_internal(a.ip()))
            .then(|| refusal(host))
    }
}

fn normal_host(host: &str) -> String {
    host.trim_matches(['[', ']'])
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

pub(crate) fn refusal(host: &str) -> String {
    format!(
        "{host} is inside the server's own network (loopback, a private range or cloud metadata), so http/request@1 does not call it; name it as a service in blok.json services, or set BLOK_HTTP_ALLOW_PRIVATE=1"
    )
}

/// Loopback, unspecified, private (RFC 1918, ULA), shared (CGNAT, which also holds some cloud
/// metadata), link-local (169.254.169.254), multicast and broadcast, in either IP version,
/// including IPv4 written as IPv6 (mapped, compatible, or behind a NAT64 prefix).
pub fn is_internal(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => internal_v4(v4),
        IpAddr::V6(v6) => match v6
            .to_ipv4_mapped()
            .or_else(|| compat_v4(v6))
            .or_else(|| nat64_v4(v6))
        {
            Some(v4) => internal_v4(v4),
            None => internal_v6(v6),
        },
    }
}

/// The IPv4 address behind the well-known NAT64 prefix `64:ff9b::/96` (RFC 6052) or the local-use
/// `64:ff9b:1::/48` (RFC 8215, its last 32 bits): on an IPv6-only host with DNS64, the NAT64
/// gateway sends `64:ff9b::a00:5` to `10.0.0.5`.
fn nat64_v4(ip: Ipv6Addr) -> Option<Ipv4Addr> {
    let s = ip.segments();
    let o = ip.octets();
    let well_known = s[..6] == [0x64, 0xff9b, 0, 0, 0, 0];
    let local_use = s[..3] == [0x64, 0xff9b, 1];
    (well_known || local_use).then(|| Ipv4Addr::new(o[12], o[13], o[14], o[15]))
}

fn internal_v4(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || a == 0
        || (a == 100 && (64..128).contains(&b))
        || (a == 192 && b == 0 && ip.octets()[2] == 0)
        || ip == Ipv4Addr::new(168, 63, 129, 16)
}

fn internal_v6(ip: Ipv6Addr) -> bool {
    let first = ip.segments()[0];
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (first & 0xfe00) == 0xfc00
        || (first & 0xffc0) == 0xfe80
        || (first & 0xffc0) == 0xfec0
}

/// `::a.b.c.d` (deprecated IPv4-compatible), which some stacks still route to IPv4.
fn compat_v4(ip: Ipv6Addr) -> Option<Ipv4Addr> {
    let o = ip.octets();
    let low = Ipv4Addr::new(o[12], o[13], o[14], o[15]);
    (o[..12] == [0; 12] && u32::from(low) > 1).then_some(low)
}

/// The DNS resolver of a guarded client: the system resolver, minus internal addresses for a
/// host the project did not name.
#[derive(Debug, Clone)]
pub(crate) struct GuardedResolver {
    pub(crate) guard: OutboundGuard,
}

impl Resolve for GuardedResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let guard = self.guard.clone();
        Box::pin(async move {
            let host = name.as_str().to_owned();
            let found: Vec<SocketAddr> =
                tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            let allowed: Vec<SocketAddr> = if guard.trusts(&host) {
                found
            } else {
                found.into_iter().filter(|a| !is_internal(a.ip())).collect()
            };
            if allowed.is_empty() {
                return Err(refusal(&host).into());
            }
            let addrs: Addrs = Box::new(allowed.into_iter());
            Ok(addrs)
        })
    }
}

/// `builder`, which reaches no internal address by a name either, except for the hosts `guard`
/// trusts. It goes through no proxy, which would find the names itself: whoever sends checks the
/// address too, with [`OutboundGuard::refuse_url`].
pub fn guarded(builder: reqwest::ClientBuilder, guard: &OutboundGuard) -> reqwest::ClientBuilder {
    builder.no_proxy().dns_resolver(Arc::new(GuardedResolver {
        guard: guard.clone(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED))
    }

    #[test]
    fn the_servers_own_network_is_internal() {
        for s in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.100.100.200",
            "168.63.129.16",
            "0.0.0.0",
            "::1",
            "::",
            "fd00::1",
            "fe80::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "::127.0.0.1",
            "64:ff9b::7f00:1",
            "64:ff9b::a9fe:a9fe",
            "64:ff9b::10.0.0.5",
            "64:ff9b:1::a00:5",
        ] {
            assert!(is_internal(ip(s)), "{s} should be internal");
        }
        for s in [
            "8.8.8.8",
            "1.1.1.1",
            "2606:4700:4700::1111",
            "172.32.0.1",
            "64:ff9b::808:808",
        ] {
            assert!(!is_internal(ip(s)), "{s} should be public");
        }
    }

    /// BLOK-175: behind a proxy the guard resolves the name itself, so `localhost` (or a name an
    /// attacker points at 127.0.0.1) is refused before the proxy ever sees it.
    #[tokio::test]
    #[allow(clippy::unwrap_used)]
    async fn a_name_resolving_inside_is_refused_before_a_proxy_resolves_it() {
        let guard = OutboundGuard::trusting(["http://api.localhost:8080"]);
        let url = |s: &str| reqwest::Url::parse(s).unwrap();
        assert!(
            guard
                .refuse_by_dns(&url("http://localhost:3000/"))
                .await
                .is_some()
        );
        assert!(
            guard
                .refuse_by_dns(&url("http://api.localhost:8080/x"))
                .await
                .is_none()
        );
        assert!(
            guard
                .refuse_by_dns(&url("http://does-not-resolve.invalid/"))
                .await
                .is_none()
        );
    }

    #[test]
    fn a_literal_is_refused_unless_a_service_names_it() {
        let guard = OutboundGuard::trusting(["http://10.0.0.5:8080", "https://payments.internal"]);
        let url = |s: &str| reqwest::Url::parse(s).ok();
        let refused = |s: &str| url(s).and_then(|u| guard.refuse_url(&u)).is_some();
        assert!(refused("http://169.254.169.254/metadata"));
        assert!(refused("http://[::ffff:7f00:1]/"));
        assert!(refused("http://127.0.0.1:3000/x"));
        assert!(!refused("http://10.0.0.5:8080/charges"));
        assert!(!refused("https://example.com/hook"));
        assert!(!refused("https://8.8.8.8/"));
    }
}
