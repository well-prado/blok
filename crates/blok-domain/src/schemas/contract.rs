//! The v1 schema of a node contract (`nodes/v1/<name>/<name>.contract.json`), built from the
//! shapes `crate::contract::NodeContract` parses, plus `reuse`, which `blokctl doctor --reuse`
//! reads.

use serde_json::{Value, json};

use super::{boolean, closed, document, map_of, schema_key, string, strings, user_schema};

/// The v1 node contract schema.
pub fn contract_v1() -> Value {
    let mut doc = document(
        "contract",
        "BLOK node contract, schema v1",
        "A node's language-neutral contract: its id, input and output schemas, the errors it \
         may answer and the effects it has. The handler beside it is held to it.",
    );
    doc.insert("type".to_owned(), json!("object"));
    doc.insert("required".to_owned(), json!(["id", "input", "output"]));
    doc.insert("additionalProperties".to_owned(), json!(false));
    let mut props = contract_basics();
    if let (Some(props), Value::Object(more)) = (props.as_object_mut(), contract_extras()) {
        props.extend(more);
    }
    doc.insert("properties".to_owned(), props);
    Value::Object(doc)
}

fn contract_basics() -> Value {
    json!({
        "$schema": schema_key(),
        "id": string("The node's id, domain/name@<major> (orders/create@1): steps call it by this."),
        "kind": { "enum": ["node", "workflow"], "description": "node (the default) or workflow." },
        "title": string("What people call it in Studio (Charge a card); made from the id when absent."),
        "icon": { "type": "string", "pattern": "^[a-z0-9-]+$", "description": "The name of its icon in Studio: a service (stripe) or a thing (mail)." },
        "description": string("What the node does, shown in Studio, the catalog and generated types."),
        "input": user_schema("What the node takes; a call with an input it refuses fails with invalid_input before the handler runs."),
        "output": user_schema("What the node returns; keep it closed (additionalProperties: false). An output it refuses fails the call with invalid_output."),
        "errors": strings("The business error codes the handler may throw (snake_case). Any other code fails the call as an undeclared error."),
        "errorMeanings": map_of(json!({ "type": "string" }), "An error code to what it means; a code here counts as declared."),
        "errorInputs": map_of(json!({ "type": "array", "items": { "type": "string" } }), "A declared error the node raises only when a step gives it one of these inputs ({ \"unknown_timezone\": [\"timezone\"] }): blokctl check asks a route to map it only for a step that sets one of them. \"onBusy=fail\" means the input with that value (its default when the step leaves it out)."),
        "effects": strings("What the node changes outside its output: db (the project database), db.read (reads it only), db.touch (writes that may be lost or repeated without harm, like last_used_at), http, http.read, network, network.read, local.read (looks at the machine it runs on and changes nothing), stream.source (listens to a broker for a stream trigger, through ctx.deliver), email, payment, money, ... A node with no effect may run again when a crashed run is replayed; a step whose node has an effect other than db.read, kv.read and db.touch makes its run durable."),
        "retryable": strings("Declared errors that mean nothing was done (an outage, a rate limit): a durable run retries the step on them with backoff; every other declared error fails it at once."),
        "nothingDone": strings("Retryable errors that mean the call did nothing outside, on every path of the handler that raises them (a 429 on its only write): a start that ended with one is not counted in ctx.stepStarts, so a node that sends only on its first start sends on the retry. Not for a node whose earlier call may have gone through, nor for timeout."),
        "keepsWrites": strings("Declared errors after which what the step wrote with ctx.sql is kept (a counted login try, a session ended because its token was replayed); every other error rolls the step's writes back. Needs effect db, and never holds a retryable error."),
        "implements": { "type": "string", "pattern": "^[a-z0-9-]+/[a-z0-9-]+@[0-9]+$", "description": "The family interface this node provides (email/send@1; ADR 0045): blokctl check checks the node fits it, and blok.json providers can point a step naming the interface at this node." },
        "retries": { "type": "integer", "minimum": 0, "description": "A durable run tries a step that fails with a retryable error up to retries + 1 times (5 when 0)." },
        "idempotent": boolean("Calling the node again with the same input changes nothing more."),
        "timeoutMs": { "type": "integer", "minimum": 0, "description": "How long a call may take, in milliseconds, before it fails with timeout." },
        "implemented": boolean("false marks a contract whose handler is not written yet (true when absent)."),
        "connections": map_of(connection(), "The outside credentials the handler reads from ctx.connections, by handle (never process.env or os.environ).")
    })
}

fn contract_extras() -> Value {
    json!({
        "capabilityManifest": { "type": "object", "description": "Operational risk metadata of a WASI package node: version, classification, effects, capabilities, secrets (names only), determinism, idempotency, maturity, resources, runtimes, triggers." },
        "uses": closed(
            "What the node's code may import from outside its own folder; blokctl check flags any other import that leaves it.",
            json!({
                "modules": strings("Shared modules by id (orders/lib@1): a folder holding a module.json with that id."),
                "packages": map_of(json!({ "type": "string" }), "Third-party packages by name, with the version they need (npm, PyPI, RubyGems ranges; Go and Rust versions, locked by blokctl deps lock).")
            }),
            &[],
        ),
        "writes": user_schema("One piece the node hands ctx.write while it works (a model's text as it comes; ADR 0071). ctx.write is there only while a caller listens, so the handler tests for it and returns its whole output either way. JavaScript, TypeScript and Python handlers."),
        "properties": { "type": "array", "items": property(), "description": "Claims about every call (ADR 0040), checked by blokctl test --properties on generated inputs." },
        "proof": proof(),
        "reuse": closed(
            "The answer to \"does this already exist?\" (blokctl doctor --reuse fails while a custom node that looks like something ready-made has no why).",
            json!({
                "checked": strings("The built-in nodes, blocks and catalog nodes looked at before writing this one."),
                "why": string("Why none of them does the job.")
            }),
            &[],
        )
    })
}

fn connection() -> Value {
    closed(
        "A managed connection the node needs.",
        json!({
            "provider": string("The connection's provider (stripe, slack, sql, ...), as blokctl connection add names it."),
            "optional": boolean("The node runs without it (false when absent)."),
            "fields": { "type": "object", "description": "The fields the connection holds, as the catalog lists them (blokctl node publish)." }
        }),
        &["provider"],
    )
}

fn property() -> Value {
    closed(
        "One property: a claim over input and output that every call must keep.",
        json!({
            "name": string("The property's name, shown when it breaks."),
            "holds": string("The claim, over input and output: paths with [*], integer arithmetic, == != < <= > >=, ! && || =>, sum len min max abs contains, all/any/count(list, predicate)."),
            "when": string("Only inputs for which this holds (over input alone) are checked."),
            "errors": { "enum": ["allowed", "forbidden"], "description": "Whether a declared error counts as a valid answer (allowed, the default) or breaks the property." }
        }),
        &["name", "holds"],
    )
}

fn proof() -> Value {
    closed(
        "A machine-checked proof of a model of the node (ADR 0043), checked by blokctl prove.",
        json!({
            "prover": { "enum": ["lean"], "description": "The prover." },
            "spec": { "type": "string", "pattern": "^proofs/", "description": "The spec file, under the node's proofs/ folder." },
            "theorems": strings("The theorems it must prove (Split.postings_add_up)."),
            "axioms": strings("Axioms beyond the prover's standard ones it may rest on (none by default).")
        }),
        &["prover", "spec", "theorems"],
    )
}
