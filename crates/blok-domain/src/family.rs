//! The catalog node standard (ADR 0045): the common error codes a node with a connection
//! declares, and family interfaces (`"implements": "email/send@1"`) that let a workflow name what
//! it needs (`"node": "email/send@1"`) while blok.json `"providers"` picks who does it.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::{Branch, Entry, JsonSchema, NodeContract, Workflow};

/// The common error codes and whether a durable run retries each one (`timeout` only when the
/// node sends an idempotency key, so it is not forced either way).
pub const COMMON_ERRORS: &[&str] = &[
    "invalid_input",
    "unauthorized",
    "forbidden",
    "not_found",
    "conflict",
    "provider_rejected",
    "quota_exceeded",
    "rate_limited",
    "upstream_unavailable",
    "timeout",
    "maybe_sent",
    "invalid_signature",
];

/// Common codes that mean the effect may have happened, so a retry could do it twice (BLOK-398).
const NEVER_RETRY: &[&str] = &["maybe_sent"];

/// Common codes that mean nothing was done and always go in `"retryable"`.
pub const MUST_RETRY: &[&str] = &["rate_limited", "upstream_unavailable"];

/// Endings of a provider's own code that only rename a common one (`asaas_unreachable`).
const RENAMED: &[&str] = &[
    "refused",
    "unreachable",
    "rate_limited",
    "unauthorized",
    "not_found",
    "overloaded",
    "forbidden",
    "conflict",
    "timeout",
    "bad_signature",
];

/// A family interface: what every provider of `email/send@1` accepts and answers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Interface {
    pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    pub input: JsonSchema,
    pub output: JsonSchema,
    #[serde(default)]
    pub errors: Vec<String>,
}

const BUILTIN: &str = include_str!("../interfaces/interfaces.json");

/// The interfaces the core ships, by id (the catalog's `interfaces/`, one per family verb).
pub fn builtin_interfaces() -> BTreeMap<String, Interface> {
    serde_json::from_str::<Vec<Interface>>(BUILTIN)
        .unwrap_or_default()
        .into_iter()
        .map(|i| (i.id.clone(), i))
        .collect()
}

/// The prefix a provider's own error codes carry: the id's first segment, `-` as `_`
/// (`google-drive/upload@1` gives `google_drive`).
pub fn provider_prefix(id: &str) -> String {
    id.split('/').next().unwrap_or(id).replace('-', "_")
}

/// Connection providers that hold a local key rather than reach a service (a JWT or HMAC secret,
/// another database, the OIDC provider's own issuer and sealing key in `oauth`): a node
/// with only these is not a provider of a service.
const LOCAL_CONNECTIONS: &[&str] = &["jwt", "secret", "sql", "oauth"];

/// Whether the node talks to an outside service: it has a connection other than a local key.
pub fn is_provider(contract: &NodeContract) -> bool {
    contract
        .connections
        .values()
        .any(|c| !LOCAL_CONNECTIONS.contains(&c.provider.as_str()))
}

/// Where a node with a connection strays from the standard's errors: a code neither common nor
/// prefixed with its provider, a prefixed code that renames a common one, or `rate_limited` /
/// `upstream_unavailable` declared but not retryable. A node without a service connection (none,
/// or only a local key) is not a provider, so its own business codes are its business. `fixed` are
/// codes the project cannot rename: the ones an official block's node was released with.
pub fn standard_findings(contract: &NodeContract, fixed: &BTreeSet<String>) -> Vec<String> {
    if !is_provider(contract) {
        return Vec::new();
    }
    let id = &contract.id;
    let prefix = format!("{}_", provider_prefix(id));
    let mut out = Vec::new();
    for code in contract.all_error_codes() {
        if COMMON_ERRORS.contains(&code.as_str()) || fixed.contains(&code) {
            continue;
        }
        let Some(own) = code.strip_prefix(&prefix) else {
            out.push(format!(
                "{id}: error \"{code}\" is neither a common code (invalid_input, unauthorized, forbidden, not_found, conflict, provider_rejected, quota_exceeded, rate_limited, upstream_unavailable, timeout, maybe_sent, invalid_signature) nor prefixed \"{prefix}\"."
            ));
            continue;
        };
        if let Some(common) = RENAMED
            .iter()
            .find(|r| own == **r || own.ends_with(&format!("_{r}")))
        {
            out.push(format!(
                "{id}: error \"{code}\" renames a common code (\"{common}\"): declare the common one, so a workflow handles every provider alike."
            ));
        }
    }
    for code in MUST_RETRY {
        if contract.declares_error(code) && !contract.retryable.iter().any(|r| r == code) {
            out.push(format!(
                "{id}: \"{code}\" means nothing was done: list it in \"retryable\" so a durable run retries the step."
            ));
        }
    }
    for code in NEVER_RETRY {
        if contract.retryable.iter().any(|r| r == code) {
            out.push(format!(
                "{id}: \"{code}\" means the effect may have happened: take it out of \"retryable\", or a durable run could do it twice."
            ));
        }
    }
    out
}

fn props(schema: &JsonSchema) -> Vec<&str> {
    schema
        .properties
        .as_ref()
        .map(|p| p.keys().map(String::as_str).collect())
        .unwrap_or_default()
}

fn required(schema: &JsonSchema) -> Vec<&str> {
    schema
        .required
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(String::as_str)
        .collect()
}

/// Every field a call may have to carry: the ones `schema` requires, and the ones a member of its
/// `oneOf` or `anyOf` does (`amountCents` or `full`).
fn may_require(schema: &JsonSchema) -> BTreeSet<&str> {
    let members = [&schema.one_of, &schema.any_of];
    let chosen = members.into_iter().flatten().flatten().flat_map(required);
    required(schema).into_iter().chain(chosen).collect()
}

/// Whether a node fits the interface it claims: it takes every field the interface requires (each
/// one a choice between fields may ask for included), it
/// requires no field the interface lacks (a caller of the interface could not give it), and its
/// output requires every field the interface's does.
pub fn implements_problems(contract: &NodeContract, interface: &Interface) -> Vec<String> {
    let (id, of) = (&contract.id, &interface.id);
    let mut out = Vec::new();
    let accepts = props(&contract.input);
    for field in may_require(&interface.input) {
        if !accepts.contains(&field) {
            out.push(format!(
                "{id} implements {of}, and its input does not take \"{field}\", which the interface requires."
            ));
        }
    }
    let offered = props(&interface.input);
    for field in required(&contract.input) {
        if !offered.contains(&field) {
            out.push(format!(
                "{id} implements {of}, and requires the input \"{field}\", which the interface does not have: a caller of {of} could not give it."
            ));
        }
    }
    let answers = required(&contract.output);
    for field in required(&interface.output) {
        if !answers.contains(&field) {
            out.push(format!(
                "{id} implements {of}, and its output does not require \"{field}\", which the interface answers."
            ));
        }
    }
    out
}

/// Calls `visit` on every step's node id, nested ones included.
pub fn for_each_node_mut(entries: &mut [Entry], visit: &mut dyn FnMut(&mut String)) {
    for entry in entries {
        match entry {
            Entry::Step(step) => {
                visit(&mut step.node);
                for nested in [step.on_error.as_mut(), step.undo.as_mut()]
                    .into_iter()
                    .flatten()
                {
                    for_each_node_mut(nested, visit);
                }
            }
            Entry::Conditions { conditions } => {
                for branch in conditions {
                    let (Branch::If { steps, .. } | Branch::Else { steps }) = branch;
                    for_each_node_mut(steps, visit);
                }
            }
            Entry::Parallel { parallel } => for_each_node_mut(parallel, visit),
            Entry::Transaction(tx) => for_each_node_mut(&mut tx.steps, visit),
            Entry::Fail(_) | Entry::Wait(_) => {}
        }
    }
}

/// Points every step that names an interface with a provider in `providers` at that provider.
pub fn resolve_providers(workflow: &mut Workflow, providers: &BTreeMap<String, String>) {
    if providers.is_empty() {
        return;
    }
    for_each_node_mut(&mut workflow.steps, &mut |node| {
        if let Some(provider) = providers.get(node.as_str()) {
            node.clone_from(provider);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contract(value: &serde_json::Value) -> NodeContract {
        serde_json::from_value(value.clone()).unwrap_or_else(|e| panic!("{e}"))
    }

    #[test]
    fn the_core_ships_the_catalog_interfaces() {
        let all = builtin_interfaces();
        assert!(all.len() >= 36, "{}", all.len());
        assert!(all.contains_key("email/send@1"));
        for interface in all.values() {
            for code in &interface.errors {
                assert!(
                    COMMON_ERRORS.contains(&code.as_str()),
                    "{}: {code}",
                    interface.id
                );
            }
        }
    }

    #[test]
    fn a_provider_declares_common_or_prefixed_errors_and_retries_outages() {
        let node = contract(&serde_json::json!({
            "id": "asaas/create-charge@1", "input": {}, "output": {},
            "connections": { "asaas": { "provider": "asaas" } },
            "errors": ["invalid_input", "asaas_customer_blocked", "card_declined", "asaas_unreachable", "rate_limited"]
        }));
        let found = standard_findings(&node, &BTreeSet::new()).join("\n");
        assert!(found.contains("\"card_declined\" is neither"), "{found}");
        assert!(found.contains("\"asaas_unreachable\" renames"), "{found}");
        assert!(
            found.contains("\"rate_limited\" means nothing was done"),
            "{found}"
        );
        assert!(!found.contains("asaas_customer_blocked"), "{found}");
        let mut own = node.clone();
        own.connections.clear();
        assert_eq!(
            standard_findings(&own, &BTreeSet::new()),
            Vec::<String>::new()
        );
        let mut signs = node.clone();
        signs.connections =
            serde_json::from_value(serde_json::json!({ "jwt": { "provider": "jwt" } }))
                .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            standard_findings(&signs, &BTreeSet::new()),
            Vec::<String>::new()
        );
    }

    /// BLOK-398: the code of a send nobody can confirm is common, and never retried.
    #[test]
    fn a_send_that_may_have_happened_is_a_common_code_and_never_retried() {
        let mut node = contract(&serde_json::json!({
            "id": "mail/send-template@2", "input": {}, "output": {},
            "connections": { "mail": { "provider": "mail" } },
            "errors": ["maybe_sent"]
        }));
        assert_eq!(
            standard_findings(&node, &BTreeSet::new()),
            Vec::<String>::new()
        );
        node.retryable = vec!["maybe_sent".to_owned()];
        let found = standard_findings(&node, &BTreeSet::new());
        assert!(
            found.len() == 1 && found[0].contains("may have happened"),
            "{found:?}"
        );
    }

    #[test]
    fn implements_checks_inputs_and_outputs_against_the_interface() {
        let interfaces = builtin_interfaces();
        let Some(send) = interfaces.get("email/send@1") else {
            panic!("no email/send@1");
        };
        let fits = contract(&serde_json::json!({
            "id": "resend/send-email@1",
            "input": { "type": "object", "required": ["to", "from", "subject"],
                "properties": { "to": {}, "from": {}, "subject": {}, "html": {} } },
            "output": { "type": "object", "required": ["id", "provider"], "properties": { "id": {}, "provider": {} } }
        }));
        assert_eq!(implements_problems(&fits, send), Vec::<String>::new());
        let wrong = contract(&serde_json::json!({
            "id": "x/send@1",
            "input": { "type": "object", "required": ["to", "template"],
                "properties": { "to": {}, "template": {} } },
            "output": { "type": "object", "required": ["id"], "properties": { "id": {} } }
        }));
        let found = implements_problems(&wrong, send).join("\n");
        assert!(found.contains("does not take \"from\""), "{found}");
        assert!(found.contains("requires the input \"template\""), "{found}");
        assert!(found.contains("does not require \"provider\""), "{found}");
    }

    /// BLOK-341: a refund says how much, or that it is all: a node that knows no `full` would take
    /// a call for everything as one with no amount.
    #[test]
    fn a_node_takes_every_field_an_interface_lets_a_caller_choose() {
        let interfaces = builtin_interfaces();
        let Some(refund) = interfaces.get("payment/refund@2") else {
            panic!("no payment/refund@2");
        };
        let node = |fields: serde_json::Value| {
            contract(&serde_json::json!({
                "id": "x/refund@2",
                "input": { "type": "object", "required": ["id"], "properties": fields },
                "output": { "type": "object", "required": ["id", "status", "provider"],
                    "properties": { "id": {}, "status": {}, "provider": {} } }
            }))
        };
        let fits = node(serde_json::json!({ "id": {}, "amountCents": {}, "full": {} }));
        assert_eq!(implements_problems(&fits, refund), Vec::<String>::new());
        let old = node(serde_json::json!({ "id": {}, "amountCents": {} }));
        let found = implements_problems(&old, refund);
        assert!(
            found.len() == 1 && found[0].contains("does not take \"full\""),
            "{found:?}"
        );
        for (input, taken) in [
            (serde_json::json!({ "id": "c" }), false),
            (serde_json::json!({ "id": "c", "amountCents": 100 }), true),
            (serde_json::json!({ "id": "c", "full": true }), true),
            (serde_json::json!({ "id": "c", "full": false }), false),
            (
                serde_json::json!({ "id": "c", "amountCents": 100, "full": true }),
                false,
            ),
        ] {
            let checked = crate::schema::validate_fields(&refund.input, input.clone());
            assert_eq!(checked.is_ok(), taken, "{input}");
        }
    }

    #[test]
    fn providers_point_nested_steps_at_the_chosen_node() {
        let mut wf: Workflow = serde_json::from_value(serde_json::json!({
            "name": "w", "steps": [
                { "conditions": [ { "if": "${request.body.a} == 1", "steps": [
                    { "name": "mail", "node": "email/send@1" } ] } ] },
                { "name": "other", "node": "data/map@1" }
            ]
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        let providers =
            BTreeMap::from([("email/send@1".to_owned(), "smtp/send-email@1".to_owned())]);
        resolve_providers(&mut wf, &providers);
        let mut seen = Vec::new();
        for_each_node_mut(&mut wf.steps, &mut |n| seen.push(n.clone()));
        assert_eq!(seen, ["smtp/send-email@1", "data/map@1"]);
    }
}
