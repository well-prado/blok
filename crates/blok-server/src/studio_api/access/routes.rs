//! What each route of the Studio's API asks of a caller. A route that is not here is refused to
//! everybody: `every_route_says_who_may_call_it` fails until it gets its line.

use blok_engine::studio_access::Permission::{self, Edit, Operate, See, SeeTables, SeeValues};

/// What a route asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Need {
    /// Answers before a sign-in, and then only what the sign-in page needs.
    Anyone,
    /// Every one of these.
    All(&'static [Permission]),
    /// To see; who may not see the data gets the answer without it.
    SeeWithoutData,
    /// To manage keys and read the record: a key with the permissions of a keeper.
    Keys,
}

/// What happens when an action is done twice, the app having died at the first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Again {
    /// The same as once.
    Same,
    /// The same as once when both carry one `Idempotency-Key`.
    SameWithKey,
    /// Maybe something else (another run holds the key by now, another run failed), so it is not
    /// done again.
    Never,
}

pub(crate) struct Rule {
    pub method: &'static str,
    pub path: &'static str,
    pub need: Need,
    /// Whether it does something, so it goes in the record.
    pub acts: bool,
    /// The app does it, not a Studio in a process of its own, which holds no worker, no
    /// connection to the outside and no run.
    pub in_app: Option<Again>,
}

impl Rule {
    const fn in_app(self, again: Again) -> Self {
        Self {
            in_app: Some(again),
            ..self
        }
    }
}

const SEE: Need = Need::All(&[See]);
const DATA: Need = Need::All(&[See, SeeValues]);
/// The rows of the app's tables. Their routes record what was looked for by themselves.
const TABLES: Need = Need::All(&[See, SeeTables]);
const OPERATE: Need = Need::All(&[See, Operate]);
const EDIT: Need = Need::All(&[See, Edit]);
/// Runs the code somebody writes: it reads data and changes the app.
const RUN_CODE: Need = Need::All(&[See, SeeValues, Edit]);

const fn get(path: &'static str, need: Need) -> Rule {
    Rule {
        method: "GET",
        path,
        need,
        acts: false,
        in_app: None,
    }
}

const fn act(method: &'static str, path: &'static str, need: Need) -> Rule {
    Rule {
        method,
        path,
        need,
        acts: true,
        in_app: None,
    }
}

/// A `POST` that changes nothing: its question does not fit in an address.
const fn ask(path: &'static str, need: Need) -> Rule {
    Rule {
        method: "POST",
        path,
        need,
        acts: false,
        in_app: None,
    }
}

pub(crate) const RULES: &[Rule] = &[
    get("/__blok/api/v1", Need::Anyone),
    ask("/__blok/api/v1/session", Need::Anyone),
    Rule {
        method: "DELETE",
        path: "/__blok/api/v1/session",
        need: Need::Anyone,
        acts: false,
        in_app: None,
    },
    get("/__blok/api/v1/keys", Need::Keys),
    act("POST", "/__blok/api/v1/keys", Need::Keys),
    act("DELETE", "/__blok/api/v1/keys/:id", Need::Keys),
    get("/__blok/api/v1/audit", Need::Keys),
    get("/__blok/api/v1/runs", Need::SeeWithoutData),
    get("/__blok/api/v1/runs/count", SEE),
    get("/__blok/api/v1/runs/schedules", SEE),
    get("/__blok/api/v1/runs/compare", Need::SeeWithoutData),
    get("/__blok/api/v1/runs/export", DATA),
    act("POST", "/__blok/api/v1/runs/rerun", OPERATE).in_app(Again::Never),
    get("/__blok/api/v1/runs/rerun/:batch", Need::SeeWithoutData),
    act("POST", "/__blok/api/v1/runs/delete", OPERATE).in_app(Again::Never),
    get("/__blok/api/v1/runs/deletions", SEE),
    get("/__blok/api/v1/runs/:id", Need::SeeWithoutData),
    get("/__blok/api/v1/live", Need::SeeWithoutData),
    get("/__blok/api/v1/workflows", SEE),
    get("/__blok/api/v1/workflows/*id", SEE),
    get("/__blok/api/v1/map", SEE),
    get("/__blok/api/v1/nodes", SEE),
    get("/__blok/api/v1/nodes/*id", SEE),
    get("/__blok/api/v1/ai/usage", SEE),
    get("/__blok/api/v1/schedules", Need::SeeWithoutData),
    ask("/__blok/api/v1/check", SEE),
    get("/__blok/api/v1/ai/key", SEE),
    act("PUT", "/__blok/api/v1/ai/key", EDIT),
    act("DELETE", "/__blok/api/v1/ai/key", EDIT),
    // It writes nothing here, but spends in the person's account, and records itself.
    ask("/__blok/api/v1/ask", EDIT),
    act("POST", "/__blok/api/v1/try", RUN_CODE),
    get("/__blok/api/v1/connections", SEE),
    get("/__blok/api/v1/connections/:name", SEE),
    act("PUT", "/__blok/api/v1/connections/:name", EDIT),
    act("DELETE", "/__blok/api/v1/connections/:name", EDIT),
    get("/__blok/api/v1/connections/:name/versions", SEE),
    get("/__blok/api/v1/connections/:name/reads", SEE),
    act("POST", "/__blok/api/v1/connections/:name/connect", EDIT),
    act("POST", "/__blok/api/v1/connections/:name/disconnect", EDIT),
    act("POST", "/__blok/api/v1/connections/:name/test", EDIT).in_app(Again::Never),
    get("/__blok/api/v1/files/*file", SEE),
    act("PUT", "/__blok/api/v1/files/*file", EDIT),
    get("/__blok/api/v1/drafts", SEE),
    act("PUT", "/__blok/api/v1/drafts/*file", EDIT),
    act("DELETE", "/__blok/api/v1/drafts/*file", EDIT),
    act("POST", "/__blok/api/v1/changes", EDIT),
    get("/__blok/api/v1/layout/*file", SEE),
    act("PUT", "/__blok/api/v1/layout/*file", EDIT),
    get("/__blok/api/v1/pauses", SEE),
    act("PUT", "/__blok/api/v1/pauses/*workflow", OPERATE).in_app(Again::Same),
    act("DELETE", "/__blok/api/v1/pauses/*workflow", OPERATE).in_app(Again::Same),
    get("/__blok/api/v1/queues", Need::SeeWithoutData),
    get("/__blok/api/v1/queues/:queue/dead", Need::SeeWithoutData),
    act("POST", "/__blok/api/v1/queues/:queue/retry", OPERATE).in_app(Again::Never),
    get("/__blok/api/v1/dead-letters", Need::SeeWithoutData),
    get("/__blok/api/v1/streams", Need::SeeWithoutData),
    get("/__blok/api/v1/streams/:stream/records", DATA),
    act(
        "POST",
        "/__blok/api/v1/streams/:stream/groups/:group/move",
        OPERATE,
    )
    .in_app(Again::Never),
    get("/__blok/api/v1/tables", SEE),
    get("/__blok/api/v1/tables/:table", SEE),
    ask("/__blok/api/v1/tables/:table/rows", TABLES),
    ask("/__blok/api/v1/tables/:table/row", TABLES),
    get("/__blok/api/v1/queries", SEE),
    ask("/__blok/api/v1/queries/check", SEE),
    get("/__blok/api/v1/tests", SEE),
    act("POST", "/__blok/api/v1/tests", RUN_CODE),
    act("POST", "/__blok/api/v1/tests/cases", RUN_CODE),
    get("/__blok/api/v1/tests/runs/:id", DATA),
    act("DELETE", "/__blok/api/v1/tests/runs/:id", RUN_CODE),
    get("/__blok/api/v1/tests/runs/:id/live", DATA),
    get("/__blok/api/v1/history", SEE),
    get("/__blok/api/v1/history/version", SEE),
    get("/__blok/api/v1/history/compare", SEE),
    act("POST", "/__blok/api/v1/history/restore", EDIT),
    get("/__blok/api/v1/releases", SEE),
    get("/__blok/api/v1/releases/compare", SEE),
    get("/__blok/api/v1/releases/:number", SEE),
    get("/__blok/api/v1/search", Need::SeeWithoutData),
    get("/__blok/api/v1/notices", Need::SeeWithoutData),
    // It marks what the caller itself has read, and nothing of the app.
    ask("/__blok/api/v1/notices/read", SEE),
    get("/__blok/api/v1/plans", SEE),
    act("POST", "/__blok/api/v1/plans", EDIT),
    get("/__blok/api/v1/plans/:id", SEE),
    act("DELETE", "/__blok/api/v1/plans/:id", EDIT),
    get("/__blok/api/v1/plans/:id/files/*file", SEE),
    act("PUT", "/__blok/api/v1/plans/:id/files/*file", EDIT),
    act("POST", "/__blok/api/v1/plans/:id/apply", EDIT),
    act("POST", "/__blok/api/v1/plans/:id/undo", EDIT),
    get("/__blok/api/v1/source/*file", SEE),
    get("/__blok/api/v1/settings", SEE),
    get("/__blok/api/v1/catalog", SEE),
    get("/__blok/api/v1/languages", SEE),
    get("/__blok/api/v1/publish", SEE),
    act("POST", "/__blok/api/v1/publish", EDIT),
    act("DELETE", "/__blok/api/v1/publish", EDIT),
    get("/__blok/api/v1/publish/files/*file", SEE),
    // The routes before v1.
    get("/__blok/health", SEE),
    get("/__blok/workflows", SEE),
    get("/__blok/workflows/:name", SEE),
    get("/__blok/nodes", SEE),
    get("/__blok/environments", SEE),
    get("/__blok/runtimes", SEE),
    get("/__blok/api/runtimes", SEE),
    get("/__blok/edge", SEE),
    get("/__blok/api/edge", SEE),
    get("/__blok/metrics", SEE),
    get("/__blok/runs", DATA),
    get("/__blok/runs/:id", DATA),
    get("/__blok/runs/:id/spans", DATA),
    act("POST", "/__blok/runs/:id/replay", OPERATE).in_app(Again::Same),
    get("/__blok/api/runs", DATA),
    get("/__blok/api/runs/:id", DATA),
    get("/__blok/api/runs/:id/spans", DATA),
    act("POST", "/__blok/api/runs/:id/resume", OPERATE).in_app(Again::Same),
    act("POST", "/__blok/api/runs/:id/signals/:name", OPERATE).in_app(Again::SameWithKey),
    act("POST", "/__blok/api/runs/:id/abandon", OPERATE).in_app(Again::Same),
    act("POST", "/__blok/api/runs/:id/cancel", OPERATE).in_app(Again::Same),
    act("POST", "/__blok/api/runs/:id/rerun", OPERATE).in_app(Again::SameWithKey),
    act("POST", "/__blok/api/runs/rerun", OPERATE).in_app(Again::Never),
    act("POST", "/__blok/api/keys/:key/signals/:name", OPERATE).in_app(Again::Never),
    act("POST", "/__blok/api/keys/:key/cancel", OPERATE).in_app(Again::Never),
    get("/__blok/api/queues", SEE),
    get("/__blok/api/queues/:queue/dead", DATA),
    act("POST", "/__blok/api/queues/:queue/retry", OPERATE).in_app(Again::Never),
    get("/__blok/api/metrics/query", SEE),
    get("/__blok/api/metrics/query_range", SEE),
    // A line of a log holds what the app wrote in it.
    get("/__blok/api/logs/search", DATA),
    get("/__blok/api/logs/count", SEE),
    get("/__blok/api/alerts", SEE),
    get("/__blok/api/alerts/silences", SEE),
    act("POST", "/__blok/api/alerts/silences", OPERATE),
    act("DELETE", "/__blok/api/alerts/silences/:id", OPERATE),
    get("/__blok/api/dashboards", SEE),
    get("/__blok/api/dashboards/:name", SEE),
    // What people stored beside the app: anything, so it is data.
    get("/__blok/api/metadata/:namespace", DATA),
    get("/__blok/api/metadata/:namespace/:key", DATA),
    act("PUT", "/__blok/api/metadata/:namespace/:key", EDIT),
    act("DELETE", "/__blok/api/metadata/:namespace/:key", EDIT),
    get("/__blok/saved-filters", SEE),
    act("POST", "/__blok/saved-filters", EDIT),
    act("DELETE", "/__blok/saved-filters/:key", EDIT),
    get("/__blok/webhooks", DATA),
    act("POST", "/__blok/webhooks", EDIT),
    act("DELETE", "/__blok/webhooks/:key", EDIT),
    get("/__blok/dashboards", SEE),
    act("POST", "/__blok/dashboards", EDIT),
    act("DELETE", "/__blok/dashboards/:key", EDIT),
];

/// What `method path` asks, `path` as the router names it.
pub(crate) fn rule(method: &str, path: &str) -> Option<&'static Rule> {
    let method = if method == "HEAD" { "GET" } else { method };
    let is_it = |rule: &&Rule| rule.method == method && rule.path == path;
    RULES.iter().find(is_it)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::Path;

    use super::*;

    /// The `(method, path)` of each `.route("/__blok..", get(..).post(..))` in a file.
    fn declared(text: &str, found: &mut BTreeSet<(String, String)>) {
        for call in text.split(".route(").skip(1) {
            let mut depth = 1_usize;
            let end = call.char_indices().find_map(|(at, c)| {
                match c {
                    '(' => depth += 1,
                    ')' => depth -= 1,
                    _ => {}
                }
                (depth == 0).then_some(at)
            });
            let call = &call[..end.unwrap()];
            let path = call.split('"').nth(1).unwrap_or_default();
            if !path.starts_with("/__blok") {
                continue;
            }
            let handlers = call.split_once(&format!("\"{path}\"")).unwrap().1;
            for method in ["get", "post", "put", "delete", "patch", "any"] {
                let is_called = handlers
                    .match_indices(&format!("{method}("))
                    .any(|(at, _)| {
                        let before = handlers[..at].chars().next_back();
                        before.is_none_or(|c| !c.is_alphanumeric() && c != '_' && c != ':')
                    });
                if is_called {
                    found.insert((method.to_uppercase(), path.to_owned()));
                }
            }
        }
    }

    fn read(dir: &Path, found: &mut BTreeSet<(String, String)>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            // The pages answer to everybody: they hold nothing of the app.
            if path.ends_with("screens.rs") || path.ends_with("routes.rs") {
                continue;
            }
            if path.is_dir() {
                read(&path, found);
            } else {
                declared(&std::fs::read_to_string(path).unwrap(), found);
            }
        }
    }

    #[test]
    fn every_route_says_who_may_call_it() {
        let mut routes = BTreeSet::new();
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/studio_api");
        read(&src, &mut routes);
        // What a process answers about itself through the database is on no port.
        routes.retain(|(_, path)| path != "/__blok/api/metrics/part");
        let rules: BTreeSet<_> = RULES
            .iter()
            .map(|rule| (rule.method.to_owned(), rule.path.to_owned()))
            .collect();
        assert_eq!(rules.len(), RULES.len(), "a route has two rules");
        let missing: Vec<_> = routes.difference(&rules).collect();
        assert!(
            missing.is_empty(),
            "no rule in access/routes.rs: {missing:?}"
        );
        let gone: Vec<_> = rules.difference(&routes).collect();
        assert!(gone.is_empty(), "rules of no route: {gone:?}");
    }

    /// What only the app can do. A route that operates and is left out would act in Studio's own
    /// process, where no worker runs.
    #[test]
    fn what_operates_is_done_by_the_app() {
        for rule in RULES.iter().filter(|rule| rule.need == OPERATE) {
            // The database is all they touch, and the app reads it at its next evaluation.
            let silence = rule.path.starts_with("/__blok/api/alerts/silences");
            assert_eq!(rule.in_app.is_none(), silence, "{}", rule.path);
            assert!(rule.acts, "{}", rule.path);
        }
    }

    #[test]
    fn a_change_is_always_recorded_and_never_only_to_see() {
        for rule in RULES.iter().filter(|rule| rule.acts) {
            let Need::All(needs) = rule.need else {
                assert_eq!(rule.need, Need::Keys, "{} {}", rule.method, rule.path);
                continue;
            };
            let acts = needs.contains(&Operate) || needs.contains(&Edit);
            assert!(acts, "{} {}", rule.method, rule.path);
        }
        let quiet: Vec<_> = RULES
            .iter()
            .filter(|rule| rule.method != "GET" && !rule.acts)
            .map(|rule| (rule.method, rule.path))
            .collect();
        let known = [
            ("POST", "/__blok/api/v1/session"),
            ("DELETE", "/__blok/api/v1/session"),
            ("POST", "/__blok/api/v1/check"),
            // It records itself once the model has answered.
            ("POST", "/__blok/api/v1/ask"),
            // They record themselves, with the columns somebody looked by.
            ("POST", "/__blok/api/v1/tables/:table/rows"),
            ("POST", "/__blok/api/v1/tables/:table/row"),
            // The database reads the text of a query and runs nothing.
            ("POST", "/__blok/api/v1/queries/check"),
            // The caller's own read marks, which change nothing for anybody else.
            ("POST", "/__blok/api/v1/notices/read"),
        ];
        assert_eq!(quiet, known);
    }
}
