//! `@blok/auth --with tenants` puts files of its own in place of the block's (`blocks/auth/tenants/`).
//! They must stay the same nodes and routes, tenant aside: a fix made to one file only would leave
//! the other half of the apps without it.
#![allow(clippy::unwrap_used, clippy::panic)]

use blok_registry::{BlockFile, block_features, find_builtin_block, with_features};
use serde_json::Value;

/// Their text or link names the tenant's site, so they differ by more than the tenant.
const OWN_TEXT: [&str; 2] = [
    "workflows/v1/auth/deliver-code/deliver-code.json",
    "workflows/v1/auth/deliver-link/deliver-link.json",
];

fn files(tenants: bool) -> Vec<BlockFile> {
    let auth = find_builtin_block("auth").unwrap();
    let with: Vec<String> = block_features("auth")
        .iter()
        .map(|f| f.name)
        .filter(|name| !["provider", "social"].contains(name) && (tenants || *name != "tenants"))
        .map(str::to_owned)
        .collect();
    with_features(&auth, "sql", &with).unwrap().files_for("sql")
}

/// `value` without what `tenants` adds to a contract or a workflow.
fn without_tenant(value: &Value) -> Value {
    match value {
        Value::Array(items) => items
            .iter()
            .filter(|item| *item != "tenantId")
            .map(without_tenant)
            .collect(),
        Value::Object(map) => map
            .iter()
            .filter(|(key, _)| !matches!(key.as_str(), "tenantId" | "access" | "host"))
            .map(|(key, value)| (key.clone(), without_tenant(value)))
            .filter(|(key, value)| match key.as_str() {
                "required" => *value != serde_json::json!([]),
                "auth" => *value != serde_json::json!({ "mode": "public" }),
                _ => true,
            })
            .collect(),
        Value::String(text) => Value::String(text.replace("${access.rows.0.tenantId}:", "")),
        other => other.clone(),
    }
}

#[test]
fn the_tenant_files_are_the_block_s_own_with_the_tenant_added() {
    let base = files(false);
    let mut compared = 0;
    for file in files(true) {
        let path = file.relative_path.as_str();
        let is_json = std::path::Path::new(path)
            .extension()
            .is_some_and(|ext| ext == "json");
        if !is_json || path.ends_with(".test.json") || OWN_TEXT.contains(&path) {
            continue;
        }
        let own = base
            .iter()
            .find(|f| f.relative_path == path)
            .unwrap_or_else(|| panic!("{path} is not a file of the block"));
        let parse = |text: &str| without_tenant(&serde_json::from_str(text).unwrap());
        assert_eq!(
            parse(&file.content),
            parse(&own.content),
            "{path}: change blocks/auth/{path} and blocks/auth/tenants/{path} together"
        );
        compared += 1;
    }
    assert!(compared > 40, "{compared} files compared");
}

/// A route that names no rule stops the whole app from loading.
#[test]
fn every_route_of_the_block_names_an_access_rule() {
    let rules: Value =
        serde_json::from_str(include_str!("../blocks/auth/tenants/access.json")).unwrap();
    let mut routes = 0;
    for file in files(true) {
        if !file.relative_path.starts_with("workflows/")
            || file.relative_path.ends_with(".test.json")
        {
            continue;
        }
        let workflow: Value = serde_json::from_str(&file.content).unwrap();
        if let Some(http) = workflow["trigger"].get("http") {
            let rule = http["auth"]["access"].as_str().unwrap_or_default();
            assert!(
                rules.get(rule).is_some(),
                "{}: {rule:?}",
                file.relative_path
            );
            assert_eq!(
                http["auth"]["mode"] == "required",
                rule == "tenant",
                "{}: a signed-in route checks that the user is of the site's tenant",
                file.relative_path
            );
            routes += 1;
        }
    }
    assert!(routes >= 20, "{routes} routes");
}
