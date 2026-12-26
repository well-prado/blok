//! What each app answered, minute by minute (CLOUD-491): the edge keeps running totals per host, and
//! every heartbeat sends the last minutes of them. A minute is sent again until it is old, so one that
//! a lost heartbeat carried is not lost.

use std::collections::{BTreeMap, HashMap};

use blok_cloud_core::types::{AppTraffic, Route};
use chrono::{DateTime, SecondsFormat, Utc};

use crate::edge::HostTraffic;

/// Minutes sent with each heartbeat, the one under way included.
const KEPT_MINUTES: i64 = 10;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Sums {
    requests: u64,
    errors: u64,
    time_ms: u64,
}

impl Sums {
    fn of(t: &HostTraffic) -> Self {
        Self {
            requests: t.requests,
            errors: t.errors,
            time_ms: t.time_ms,
        }
    }

    /// What came since `before`; all of it when the edge started again and counts from 0.
    fn since(self, before: Self) -> Self {
        if self.requests < before.requests {
            return self;
        }
        Self {
            requests: self.requests - before.requests,
            errors: self.errors.saturating_sub(before.errors),
            time_ms: self.time_ms.saturating_sub(before.time_ms),
        }
    }

    fn add(&mut self, more: Self) {
        self.requests += more.requests;
        self.errors += more.errors;
        self.time_ms += more.time_ms;
    }
}

/// The edge's totals at the last reading, and what each app got in each of the last minutes.
#[derive(Debug, Default)]
pub struct Traffic {
    last: Option<HashMap<String, Sums>>,
    /// By minute (since the epoch) and app.
    minutes: BTreeMap<(i64, String), Sums>,
}

impl Traffic {
    /// Takes a reading made at `now`. The first one only says where the totals stand: they may be days
    /// old. A host that no route names belongs to no app and is left out.
    pub fn read(&mut self, now: DateTime<Utc>, hosts: &[HostTraffic], routes: &[Route]) {
        let minute = now.timestamp().div_euclid(60);
        if let Some(last) = &self.last {
            for host in hosts {
                let before = last.get(&host.host).copied().unwrap_or_default();
                let new = Sums::of(host).since(before);
                let route = routes
                    .iter()
                    .find(|r| r.host.eq_ignore_ascii_case(&host.host));
                if let Some(route) = route.filter(|_| new.requests > 0) {
                    let key = (minute, route.app.clone());
                    self.minutes.entry(key).or_default().add(new);
                }
            }
        }
        self.last = Some(
            hosts
                .iter()
                .map(|h| (h.host.clone(), Sums::of(h)))
                .collect(),
        );
        self.minutes
            .retain(|(at, _), _| *at > minute - KEPT_MINUTES && *at <= minute);
    }

    /// Whether an edge that counts was read since the agent started.
    #[must_use]
    pub fn counted(&self) -> bool {
        self.last.is_some()
    }

    /// The minutes to send, oldest first.
    pub fn minutes(&self) -> Vec<AppTraffic> {
        let line = |((minute, app), sums): (&(i64, String), &Sums)| {
            let at = DateTime::from_timestamp(minute * 60, 0)?;
            Some(AppTraffic {
                app: app.clone(),
                minute: at.to_rfc3339_opts(SecondsFormat::Secs, true),
                requests: sums.requests,
                errors: sums.errors,
                time_ms: sums.time_ms,
            })
        };
        self.minutes.iter().filter_map(line).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(host: &str, app: &str) -> Route {
        Route {
            host: host.into(),
            app: app.into(),
            upstreams: vec![],
            cert_id: None,
            redirect_http: false,
        }
    }

    fn total(host: &str, requests: u64, errors: u64, time_ms: u64) -> HostTraffic {
        HostTraffic {
            host: host.into(),
            requests,
            errors,
            time_ms,
        }
    }

    fn sent(traffic: &Traffic) -> Vec<(String, String, u64, u64, u64)> {
        traffic
            .minutes()
            .into_iter()
            .map(|m| (m.minute, m.app, m.requests, m.errors, m.time_ms))
            .collect()
    }

    #[test]
    fn totals_become_minutes_of_each_app() -> Result<(), chrono::ParseError> {
        let at = |text: &str| text.parse::<DateTime<Utc>>();
        let routes = [route("Shop.test", "shop"), route("www.shop.test", "shop")];
        let mut traffic = Traffic::default();
        // Days of totals before the agent started say nothing about now.
        traffic.read(
            at("2026-12-26T10:00:05Z")?,
            &[total("shop.test", 900, 90, 9000)],
            &routes,
        );
        assert_eq!(sent(&traffic), []);
        // Both hosts of the app count, one of them asked for the first time; a stranger does not.
        let now = [
            total("shop.test", 910, 95, 9100),
            total("www.shop.test", 2, 0, 20),
            total("old.test", 5, 5, 5),
        ];
        traffic.read(at("2026-12-26T10:00:15Z")?, &now, &routes);
        let first = ("2026-12-26T10:00:00Z".into(), "shop".into(), 12, 5, 120);
        assert_eq!(sent(&traffic), std::slice::from_ref(&first));
        // The edge started again: all it counted since is new.
        traffic.read(
            at("2026-12-26T10:01:01Z")?,
            &[total("shop.test", 3, 1, 30)],
            &routes,
        );
        let second = ("2026-12-26T10:01:00Z".into(), "shop".into(), 3, 1, 30);
        assert_eq!(sent(&traffic), [first, second.clone()]);
        // Old minutes go.
        traffic.read(
            at("2026-12-26T10:10:30Z")?,
            &[total("shop.test", 3, 1, 30)],
            &routes,
        );
        assert_eq!(sent(&traffic), [second]);
        Ok(())
    }
}
