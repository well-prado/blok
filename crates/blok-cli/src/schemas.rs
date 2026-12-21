//! The versioned JSON Schemas of a BLOK 3 project (Plane BLOK-21): workflow, node contract and
//! `blok.json`, frozen at v1. Each has a stable id under [`SCHEMA_BASE`]; the policy of what may
//! change within v1 is `docs/reference/schema-policy.md`. `schemas/v1/*.json` in the repository
//! are these values, written by `blokctl reference` and checked by the `generated_docs` test.

use std::path::Path;

use blok_domain::BlokError;
use serde_json::{Value, json};

use crate::project::cli_io;

/// The schema version this blokctl reads and writes.
pub const SCHEMA_VERSION: u32 = 1;

/// Where the v1 schemas are published; a file's `"$schema"` may name one of them directly.
pub const SCHEMA_BASE: &str = "https://blok.dev/schemas/v1";

/// The schemas by file name under [`SCHEMA_BASE`], each with its value.
pub fn canonical_schemas() -> Vec<(&'static str, Value)> {
    vec![
        ("workflow.json", workflow_schema(None)),
        ("contract.json", contract_schema()),
        ("blok.json", project_config_schema()),
    ]
}

/// Writes the canonical contract and blok.json schemas into `.blok/` beside the project's own
/// workflow schema, so an editor can check a contract with `"$schema": "../../../.blok/contract.schema.json"`.
pub(crate) fn write_project_schemas(blok_dir: &Path) -> Result<(), BlokError> {
    for (file, schema) in [
        ("contract.schema.json", contract_schema()),
        ("blok.schema.json", project_config_schema()),
    ] {
        let text = serde_json::to_string_pretty(&schema)
            .map_err(|e| BlokError::unexpected(e.to_string(), "cli.schema"))?;
        std::fs::write(blok_dir.join(file), format!("{text}\n"))
            .map_err(|e| cli_io("write schema", &e))?;
    }
    Ok(())
}

/// The major version a `"$schema"` value names, when it names a published BLOK schema
/// (`https://blok.dev/schemas/v2/workflow.json` is 2). A relative path names none.
pub fn named_version(schema: &str) -> Option<u32> {
    let rest = schema.split("/schemas/v").nth(1)?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() || !rest[digits.len()..].starts_with('/') {
        return None;
    }
    digits.parse().ok()
}

/// Refuses a file written for a schema newer than this blokctl reads, instead of reading it
/// wrong: a v2 file may mean something v1 cannot express.
pub fn refuse_newer(doc: &Value, path: &Path) -> Result<(), BlokError> {
    let Some(version) = doc
        .get("$schema")
        .and_then(Value::as_str)
        .and_then(named_version)
    else {
        return Ok(());
    };
    if version <= SCHEMA_VERSION {
        return Ok(());
    }
    Err(BlokError::new(
        "schema_version_unsupported",
        format!(
            "{} is written for BLOK schema v{version}; this blokctl reads v{SCHEMA_VERSION}. Run `blokctl upgrade`.",
            path.display()
        ),
        "cli.schema",
        blok_domain::ErrorCategory::Configuration,
    ))
}

/// The project's `.blok/project-workflow.schema.json`: the v1 workflow schema with `node`
/// narrowed to this project's nodes and workflows.
pub(crate) fn project_workflow_schema(node_ids: Vec<Value>) -> Value {
    workflow_schema(Some(node_ids))
}

/// The v1 workflow schema; with `node_ids`, a step's `node` must be one of them.
pub fn workflow_schema(node_ids: Option<Vec<Value>>) -> Value {
    let mut node = json!({
        "type": "string",
        "pattern": "^[a-z0-9][a-z0-9._-]*(/[a-z0-9][a-z0-9._-]*)+@[0-9]+$",
        "description": "A node, or a workflow of this project (workflows/<name>@1): its steps run in this run, keyed under this step, and its `result` is the step's output."
    });
    let id = format!("{SCHEMA_BASE}/workflow.json");
    let mut schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": id,
        "title": "BLOK workflow (schema v1)",
        "type": "object",
        "required": ["name", "steps"],
        "properties": {
            "$schema": { "type": "string", "description": "This schema: the project's .blok/project-workflow.schema.json (relative path) or the published URL." },
            "name": { "type": "string", "description": "The workflow's name." },
            "description": { "type": "string" },
            "version": { "type": "string", "description": "Semver; its major is the @N of the workflow id (workflows/<name>@N)." },
            "trigger": trigger_schema(),
            "steps": {
                "type": "array",
                "description": "Steps run in order; an entry is a step, or a block (transaction, parallel, if, wait, ...).",
                "items": entry_schema(&node)
            },
            "result": { "description": "What the run answers; ${} templates over the request and the steps." },
            "response": response_schema()
        }
    });
    if let Some(ids) = node_ids {
        node["enum"] = Value::Array(ids);
        if let Some(obj) = node.as_object_mut() {
            obj.remove("pattern");
        }
        schema["properties"]["steps"]["items"] = entry_schema(&node);
        if let Some(obj) = schema.as_object_mut() {
            obj.remove("$id");
            obj.insert(
                "title".into(),
                json!("BLOK workflow (schema v1), this project's nodes"),
            );
            obj.insert(
                "$comment".into(),
                json!(format!("The BLOK workflow schema v1 ({id}) with `node` narrowed to this project's nodes and workflows. Written by `blokctl check`.")),
            );
        }
    }
    schema
}

/// A workflow's `trigger`: one key, the kind of event that starts a run.
fn trigger_schema() -> Value {
    json!({
        "type": "object",
        "description": "What starts a run: one of http, cron, queue, mcp (none: the workflow is only called as a step or by blokctl run).",
        "properties": {
            "http": blok_domain::http_trigger_schema(),
            "cron": {
                "type": "object",
                "required": ["schedule"],
                "properties": {
                    "schedule": { "type": "string", "description": "A cron expression (\"0 3 * * *\")." },
                    "timezone": { "type": "string" },
                    "body": { "description": "The run's request.body." }
                }
            },
            "queue": {
                "type": "object",
                "required": ["name"],
                "properties": {
                    "name": { "type": "string", "description": "The queue queue/enqueue@1 puts jobs on." },
                    "concurrency": { "type": "integer", "minimum": 1, "description": "Jobs run at once under serve --workers (1 when unset)." }
                }
            },
            "mcp": {
                "type": "object",
                "description": "An agent tool served on POST /mcp.",
                "properties": {
                    "tool": { "type": "string", "description": "The tool's name (the workflow's name when unset)." },
                    "description": { "type": "string" },
                    "auth": { "type": "object" },
                    "rateLimit": { "type": "object" },
                    "idempotent": { "type": "boolean", "description": "The same caller with the same arguments gets the same run." }
                }
            }
        }
    })
}

/// One entry of `steps`: a step, or a block of entries.
fn entry_schema(node: &Value) -> Value {
    let entries = json!({ "type": "array", "items": { "type": "object" } });
    json!({
        "type": "object",
        "description": "A step (name + node), or one of the blocks: conditions, parallel, transaction (+ steps), wait, fail.",
        "properties": {
            "name": { "type": "string", "description": "The step's name; later steps read its output as ${<name>.field}." },
            "node": node.clone(),
            "inputs": { "type": "object", "description": "The node's input; values are ${} templates." },
            "connect": { "type": "object", "description": "Connection handle of the node to a connection name of the project." },
            "if": { "type": "string", "description": "Runs the step (or the fail) only when this ${} expression is true." },
            "each": { "type": "string", "description": "Runs the step once per item of this list (${item})." },
            "concurrency": { "type": "integer", "minimum": 1, "description": "With each: items run at once." },
            "onError": entries.clone(),
            "undo": { "type": "array", "items": { "type": "object" }, "description": "Entries that undo the step when the run fails for good after it." },
            "output": {
                "type": "object",
                "description": "What the node returns at this step, narrower than its contract (a query's rows): later steps are checked against it, and the output is validated against it."
            },
            "steps": { "type": "array", "items": { "type": "object" }, "description": "With transaction: the entries of the block." },
            "conditions": { "type": "array", "items": { "type": "object" }, "description": "Branches: [{ \"if\": \"..\", \"steps\": [..] }, { \"else\": [..] }]." },
            "parallel": { "type": "array", "items": { "type": "object" }, "description": "Entries run at the same time." },
            "transaction": { "type": "string", "description": "The block's name; its steps run as one database transaction (db and db.read nodes only, no wait)." },
            "wait": {
                "type": "object",
                "description": "Parks the run: for a time (\"for\": \"1h\", \"until\") or a signal (\"event\", \"timeout\"), read as ${<name>.payload}.",
                "properties": {
                    "for": { "type": "string" },
                    "until": { "type": "string" },
                    "event": { "type": "string" },
                    "timeout": { "type": "string" }
                }
            },
            "fail": { "type": "string", "description": "Ends the run with this error code (with if: only when it holds)." },
            "message": { "type": "string" },
            "field": { "type": "string", "description": "With fail: the form field the error belongs to." }
        }
    })
}

/// The v1 node contract schema (`<name>.contract.json`).
pub fn contract_schema() -> Value {
    let mut schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": format!("{SCHEMA_BASE}/contract.json"),
        "title": "BLOK node contract (schema v1)",
        "type": "object",
        "required": ["id", "input", "output"],
        "additionalProperties": false,
        "properties": {
            "$schema": { "type": "string", "description": "This schema: .blok/contract.schema.json (relative path) or the published URL." },
            "id": { "type": "string", "pattern": "^[a-z0-9][a-z0-9._-]*(/[a-z0-9][a-z0-9._-]*)+@[0-9]+$", "description": "<family>/<name>@<major>, unique in the project." },
            "kind": { "enum": ["node", "workflow"], "default": "node" },
            "description": { "type": "string" },
            "input": { "type": "object", "description": "JSON Schema of the input." },
            "output": { "type": "object", "description": "JSON Schema of the output; closed (\"additionalProperties\": false)." },
            "errors": { "type": "array", "items": { "type": "string" }, "description": "Every business error code the handler may throw." },
            "errorMeanings": { "type": "object", "additionalProperties": { "type": "string" }, "description": "What each error code means, for the docs and the agent." },
            "retryable": { "type": "array", "items": { "type": "string" }, "description": "Declared errors that mean nothing was done (an outage, a rate limit): a durable run retries them." },
            "effects": { "type": "array", "items": { "type": "string" }, "description": "What the node changes outside its output: db, db.read, http, mail, ...; none for a pure node." },
            "idempotent": { "type": "boolean", "default": false },
            "retries": { "type": "integer", "minimum": 0, "description": "Attempts after the first on a retryable error; a durable run makes 5 attempts in all when unset." },
            "timeoutMs": { "type": "integer", "minimum": 1 },
            "implemented": { "type": "boolean", "default": true },
            "connections": {
                "type": "object",
                "description": "Connection handles (ctx.connections.<handle>) the node reads its secrets from.",
                "additionalProperties": {
                    "type": "object",
                    "required": ["provider"],
                    "additionalProperties": false,
                    "properties": { "provider": { "type": "string" }, "optional": { "type": "boolean" } }
                }
            },
            "capabilityManifest": { "type": "object" }
        }
    });
    if let Some(props) = schema["properties"].as_object_mut()
        && let Some(extra) = contract_checks_schema().as_object()
    {
        props.extend(extra.clone());
    }
    schema
}

/// The contract fields beyond its interface: what its code uses, its properties, proof and reuse.
fn contract_checks_schema() -> Value {
    let strings = json!({ "type": "array", "items": { "type": "string" } });
    json!({
            "uses": {
            "type": "object",
            "additionalProperties": false,
            "description": "What the code imports outside its folder.",
            "properties": {
                "modules": strings,
                "packages": { "type": "object", "additionalProperties": { "type": "string" } }
            }
        },
        "properties": {
            "type": "array",
            "description": "Claims checked by blokctl test --properties (ADR 0040).",
            "items": {
                "type": "object",
                "required": ["name", "holds"],
                "additionalProperties": false,
                "properties": {
                    "name": { "type": "string" },
                    "holds": { "type": "string" },
                    "when": { "type": "string" },
                    "errors": { "enum": ["allowed", "forbidden"] }
                }
            }
        },
        "proof": {
            "type": "object",
            "required": ["prover", "spec", "theorems"],
            "additionalProperties": false,
            "description": "A machine-checked proof (ADR 0043), checked by blokctl prove.",
            "properties": {
                "prover": { "enum": blok_domain::PROVERS },
                "spec": { "type": "string", "pattern": "^proofs/" },
                "theorems": strings,
                "axioms": strings
            }
        },
        "reuse": {
            "type": "object",
            "description": "Why this node exists although a built-in, block or catalog node is close (blokctl doctor --reuse).",
            "properties": { "checked": strings, "why": { "type": "string" } }
        }
    })
}

/// The generated schema of a workflow's `response`: headers, cookies, the Inertia page and the
/// redirect besides its `result`.
pub(crate) fn response_schema() -> Value {
    json!({
        "type": "object",
        "description": "Headers and cookies the http route answers with besides \"result\"; values are ${} templates.",
        "additionalProperties": false,
        "properties": {
            "page": {
                "type": "string",
                "pattern": "^[A-Za-z0-9_-]+(/[A-Za-z0-9_-]+)*$",
                "description": "The Inertia page component this route renders (\"Orders/Show\"); \"result\" is its props."
            },
            "props": page_props_schema(),
            "share": { "type": "object", "additionalProperties": { "type": "string" }, "description": "Props every page shares (${} templates); the result wins. blok.json inertia.share fills them in." },
            "flash": { "type": "object", "additionalProperties": { "type": "string" }, "description": "One-shot messages for the next page (${} templates), in its page object's flash." },
            "redirect": {
                "type": "string",
                "description": "A path on this site to send the browser to instead (\"/orders/${order.id}\"): 302, or 303 after PUT, PATCH or DELETE."
            },
            "encryptHistory": { "type": "boolean", "description": "Inertia encrypts this page in the browser's history (over blok.json inertia.encryptHistory)." },
            "clearHistory": { "type": "boolean", "description": "The client drops its encrypted history (a logout): on this page, or with redirect or location, on the next one." },
            "location": {
                "type": "string",
                "description": "A URL to load as a full page, off this site too (a payment page, an OAuth provider): an Inertia visit gets 409 with X-Inertia-Location, anything else 302 (303 after PUT, PATCH or DELETE). Never fill it from the request."
            },
            "headers": { "type": "object", "additionalProperties": { "type": "string" }, "description": "Header name to a ${} template. blok.json defaults.response.headers adds the names a route does not set (in any case)." },
            "cookies": {
                "type": "object",
                "additionalProperties": {
                    "type": "object",
                    "required": ["value"],
                    "additionalProperties": false,
                    "properties": {
                        "value": { "type": "string" },
                        "maxAge": { "type": "integer", "description": "Seconds; 0 deletes the cookie." },
                        "path": { "type": "string" },
                        "domain": { "type": "string" },
                        "httpOnly": { "type": "boolean", "default": true },
                        "secure": { "type": "boolean", "default": true },
                        "sameSite": { "enum": ["Strict", "Lax", "None"], "default": "Lax" }
                    }
                }
            }
        }
    })
}

/// How a page's props load (`"props"` next to `"page"`), in the protocol's own names.
fn page_props_schema() -> Value {
    let names = json!({ "type": "array", "items": { "type": "string" } });
    json!({
        "type": "object",
        "additionalProperties": false,
        "description": "deferred and optional props skip the first visit (a step reads ${request.wants.<prop>}); once props ship until the client holds them; merge, prepend, deepMerge and matchOn merge on a partial reload; a scroll prop is { data, previousPage, nextPage, currentPage }.",
        "properties": {
            "deferred": { "type": "object", "additionalProperties": names, "description": "Group (\"default\") to the props the client loads after the first visit." },
            "optional": names, "once": names, "merge": names, "prepend": names,
            "deepMerge": names, "matchOn": names, "scroll": names
        }
    })
}

/// The v1 `blok.json` schema: the project manifest `BlokProjectConfig` reads.
pub fn project_config_schema() -> Value {
    let strings = json!({ "type": "array", "items": { "type": "string" } });
    let mode = json!({ "enum": ["warn", "strict", "off"], "default": "warn" });
    let mut schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": format!("{SCHEMA_BASE}/blok.json"),
        "title": "BLOK project manifest, blok.json (schema v1)",
        "type": "object",
        "required": ["name", "version"],
        "properties": {
            "$schema": { "type": "string" },
            "name": { "type": "string", "description": "The app's name (BLOK Cloud names the app after it)." },
            "version": { "type": "string", "description": "The app's own version." },
            "blok": { "type": "string", "description": "The BLOK release the project was created or last upgraded with; blokctl upgrade reads and writes it." },
            "env": { "type": "array", "items": { "type": "string" }, "description": "Process variables workflows may read as ${env.NAME}, besides BLOK_PUBLIC_*. Never secrets." },
            "retention": {
                "type": "object",
                "description": "How long serve --workers keeps finished runs (ADR 0029).",
                "properties": { "age": { "type": "string", "pattern": "^([0-9]+[dh]|off)$" } }
            },
            "redact": { "type": "array", "items": { "type": "string" }, "description": "Key names hidden from logs and the Studio run API, besides the defaults." },
            "isolation": mode.clone(),
            "verify": mode,
            "verifyAllow": { "type": "object", "additionalProperties": strings },
            "services": {
                "type": "object",
                "description": "The project's services (ADR 0038).",
                "additionalProperties": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "path": { "type": "string" },
                        "url": { "type": "string" },
                        "public": { "type": "boolean" },
                        "port": { "type": "integer", "minimum": 1, "maximum": 65535 }
                    }
                }
            }
        }
    });
    if let Some(props) = schema["properties"].as_object_mut()
        && let Some(extra) = project_sections_schema().as_object()
    {
        props.extend(extra.clone());
    }
    schema
}

/// The sections of blok.json that `blokctl` commands write: runtimes, observability, defaults
/// and inertia.
fn project_sections_schema() -> Value {
    let strings = json!({ "type": "array", "items": { "type": "string" } });
    let templates = json!({ "type": "object", "additionalProperties": { "type": "string" } });
    json!({
            "runtimes": {
            "type": "object",
            "description": "The runtimes the project's handlers use.",
            "properties": {
                "enabled": {
                    "type": "object",
                    "description": "Runtime id (runtime.nodejs, runtime.python3, ...) to its settings.",
                    "additionalProperties": {
                        "type": "object",
                        "properties": {
                            "endpoint": { "type": "string", "description": "A remote gRPC sidecar; unset runs local workers." },
                            "port": { "type": "integer" },
                            "options": { "type": "object" }
                        }
                    }
                },
                "customPlugins": { "type": "array", "items": { "type": "object" } }
            }
        },
        "observability": {
            "type": "object",
            "description": "Modules blokctl obs add turned on.",
            "properties": {
                "modules": strings,
                "stackTier": { "enum": ["lite", "full"] },
                "otlpEndpoint": { "type": "string" }
            }
        },
        "defaults": {
            "type": "object",
            "properties": {
                "httpErrors": { "type": "object", "additionalProperties": { "type": "integer" }, "description": "Error code to the HTTP status every route answers it with." },
                "response": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": { "headers": templates }
                }
            }
        },
        "inertia": {
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "share": templates,
                "errorPage": { "type": "string" },
                "login": { "type": "string" },
                "encryptHistory": { "type": "boolean" }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_published_schema_names_its_major_version() {
        assert_eq!(
            named_version("https://blok.dev/schemas/v1/workflow.json"),
            Some(1)
        );
        assert_eq!(
            named_version("https://blok.dev/schemas/v12/contract.json"),
            Some(12)
        );
        assert_eq!(
            named_version("../../../.blok/project-workflow.schema.json"),
            None
        );
        assert_eq!(named_version("https://blok.dev/schemas/vnext/x.json"), None);
    }

    #[test]
    fn a_file_written_for_a_newer_schema_is_refused() {
        let path = Path::new("workflows/v1/a/a.json");
        let v1 = json!({ "$schema": "https://blok.dev/schemas/v1/workflow.json" });
        let old = json!({ "$schema": "../../../.blok/project-workflow.schema.json" });
        let v2 = json!({ "$schema": "https://blok.dev/schemas/v2/workflow.json" });
        assert!(refuse_newer(&v1, path).is_ok());
        assert!(refuse_newer(&old, path).is_ok());
        assert!(refuse_newer(&json!({}), path).is_ok());
        let err = refuse_newer(&v2, path).unwrap_err();
        assert_eq!(err.code, "schema_version_unsupported");
        assert!(err.message.contains("v2"), "{}", err.message);
    }

    #[test]
    fn every_canonical_schema_has_a_v1_id() {
        for (file, schema) in canonical_schemas() {
            assert_eq!(schema["$id"], json!(format!("{SCHEMA_BASE}/{file}")));
            assert_eq!(
                named_version(schema["$id"].as_str().unwrap()),
                Some(SCHEMA_VERSION)
            );
        }
    }

    #[test]
    fn the_project_schema_narrows_node_to_the_project() {
        let schema = project_workflow_schema(vec![json!("db/query@1")]);
        let node = &schema["properties"]["steps"]["items"]["properties"]["node"];
        assert_eq!(node["enum"], json!(["db/query@1"]));
        assert!(schema.get("$id").is_none());
        assert!(schema["$comment"].as_str().unwrap().contains(SCHEMA_BASE));
    }
}
