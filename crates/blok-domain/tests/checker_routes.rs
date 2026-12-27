//! The paths of http triggers `blokctl check` takes and refuses (BLOK-361), and `requireBody`
//! (BLOK-360).
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;

use blok_domain::{NodeContract, Workflow, check_workflows};
use serde_json::{Value, json};

fn check(triggers: &[Value]) -> String {
    let set: Vec<(String, Workflow)> = triggers
        .iter()
        .enumerate()
        .map(|(n, http)| {
            let mut result = json!({});
            if http["path"].as_str().unwrap().contains("*name") {
                result["name"] = json!("${request.params.name}");
            }
            let wf = json!({ "name": "w", "trigger": { "http": http },
                "steps": [{ "name": "noop", "node": "test/noop@1" }], "result": result });
            (
                format!("workflows/w{n}@1"),
                serde_json::from_value(wf).unwrap(),
            )
        })
        .collect();
    check_workflows(&set, &noop()).0.join(" | ")
}

fn noop() -> BTreeMap<String, NodeContract> {
    let noop = json!({ "id": "test/noop@1", "input": { "type": "object" }, "output": { "type": "object" } });
    BTreeMap::from([(
        "test/noop@1".to_owned(),
        serde_json::from_value(noop).unwrap(),
    )])
}

fn paths(paths: &[&str]) -> String {
    let get = |path: &&str| json!({ "method": "GET", "path": path });
    check(&paths.iter().map(get).collect::<Vec<_>>())
}

#[test]
fn a_wildcard_is_a_parameter() {
    assert_eq!(paths(&["/packets/*name"]), "");
    assert_eq!(
        paths(&["/packets/*name", "/packets/latest", "/packets"]),
        ""
    );
    let aliased = json!({ "method": "GET", "path": "/packets/*name",
        "aliases": [{ "path": "/v1/packets/*name" }] });
    assert_eq!(check(&[aliased]), "");
    let unnamed = json!({ "method": "GET", "path": "/packets/*name",
        "aliases": [{ "path": "/v1/packets" }] });
    assert!(check(&[unnamed]).contains("has no \":name\""));
}

#[test]
fn a_wildcard_is_the_whole_last_part() {
    for path in ["/x/*name/more", "/x/a*name", "/x/*"] {
        let said = paths(&[path]);
        assert!(
            said.contains("A wildcard has a name and is the whole last part"),
            "{path}: {said}"
        );
    }
}

#[test]
fn a_wildcard_and_a_parameter_cannot_share_a_place() {
    for other in ["/x/:id", "/x/:id/more"] {
        let said = paths(&["/x/*name", other]);
        assert_eq!(
            said.matches("cannot share a place").count(),
            1,
            "{other}: {said}"
        );
        assert!(
            said.contains("workflows/w0@1 answers /x/*name and workflows/w1@1"),
            "{said}"
        );
    }
    assert_eq!(paths(&["/x/*name", "/y/:id", "/:a", "/x/b:id"]), "");
    // One address by two methods, each with a name of its own.
    let post = json!({ "method": "POST", "path": "/x/*file" });
    assert_eq!(
        check(&[json!({ "method": "GET", "path": "/x/*name" }), post]),
        ""
    );
    assert!(paths(&["/x/*name", "/x/*other"]).contains("A route belongs to one workflow"));
    assert!(paths(&["/x", "/x/"]).contains("A route belongs to one workflow"));
}

/// Each MCP server lists its own tools, so two of them may use one name (BLOK-597).
#[test]
fn a_tool_s_name_is_taken_in_its_own_server_only() {
    let said = |servers: [Value; 2]| {
        let of = |(n, server): (usize, &Value)| {
            let tool = json!({ "tool": "search", "description": "Finds.", "server": server });
            let wf = json!({ "name": "w", "trigger": { "mcp": tool },
                "steps": [{ "name": "noop", "node": "test/noop@1" }] });
            let id = format!("workflows/w{n}@1");
            (id, serde_json::from_value(wf).unwrap())
        };
        let set: Vec<(String, Workflow)> = servers.iter().enumerate().map(of).collect();
        check_workflows(&set, &noop()).0.join(" | ")
    };
    assert_eq!(said([json!("shop"), json!("admin")]), "");
    assert_eq!(said([json!(null), json!("admin")]), "");
    let twice = "belongs to one workflow of a server";
    assert!(said([json!("shop"), json!("shop")]).contains(twice));
    assert!(said([json!(null), json!(null)]).contains(twice));
}

#[test]
fn a_route_for_any_site_signs_nobody_in() {
    let route = |method: &str, more: Value| {
        let mut route = json!({ "method": method, "path": "/x", "fromAnySite": true });
        let more = more.as_object().unwrap().clone();
        route.as_object_mut().unwrap().extend(more);
        check(&[route])
    };
    assert_eq!(route("POST", json!({})), "");
    for wrong in [
        json!({ "auth": { "mode": "optional" } }),
        json!({ "idempotency": { "cookie": "sid" } }),
    ] {
        assert!(route("POST", wrong).contains("fromAnySite"));
    }
    assert!(route("GET", json!({})).contains("fromAnySite"));
}

#[test]
fn a_required_body_needs_a_method_with_one() {
    let route = |method: &str| json!({ "method": method, "path": "/x", "requireBody": true });
    assert_eq!(check(&[route("POST")]), "");
    assert!(check(&[route("GET")]).contains("has requireBody"));
}
