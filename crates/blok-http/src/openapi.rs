//! `OpenAPI` 3.1 document generation derived directly from checked workflows (`PATTERN.md`).

use std::collections::BTreeMap;

use blok_domain::{AuthMode, JsonSchema, Workflow, WorkflowShape};
use serde_json::{Map, Value, json};

/// Generates a valid `OpenAPI` 3.1.0 document for every HTTP-triggered workflow.
pub fn openapi_document(
    title: &str,
    version: &str,
    workflows: &[(String, Workflow)],
    shapes: &BTreeMap<String, WorkflowShape>,
) -> Value {
    let mut paths = Map::new();
    let mut schemes = Map::new();

    for (id, wf) in workflows {
        let Some(http) = wf.trigger.as_ref().and_then(|t| t.http.as_ref()) else {
            continue;
        };
        let shape = shapes.get(id);
        let requires_auth = http
            .auth
            .as_ref()
            .is_some_and(|a| a.mode == AuthMode::Required);
        if requires_auth {
            schemes.insert(
                "bearerAuth".to_owned(),
                json!({ "type": "http", "scheme": "bearer" }),
            );
            if let Some(header) = http.auth.as_ref().and_then(|a| a.header.as_ref()) {
                let scheme = json!({ "type": "apiKey", "in": "header", "name": header });
                schemes.insert(header_scheme(header), scheme);
            }
        }

        let op = build_operation(id, wf, http, shape, requires_auth);
        for (n, (method, path)) in http.routes().enumerate() {
            let mut op = op.clone();
            if n > 0 {
                // An operationId names one operation of the document.
                op["operationId"] = json!(format!("{id}#{}", n + 1));
            }
            let entry = paths
                .entry(express_to_openapi_path(path))
                .or_insert_with(|| Value::Object(Map::new()));
            if let Value::Object(methods) = entry {
                methods.insert(method.as_str().to_ascii_lowercase(), op);
            }
        }
    }

    let mut doc = json!({
        "openapi": "3.1.0",
        "info": { "title": title, "version": version },
        "paths": paths,
    });
    if !schemes.is_empty()
        && let Value::Object(root) = &mut doc
    {
        root.insert(
            "components".to_owned(),
            json!({ "securitySchemes": schemes }),
        );
    }
    doc
}

/// The name in `securitySchemes` of the credential that comes in `header`: a component's name takes
/// fewer characters than a header's.
fn header_scheme(header: &str) -> String {
    let plain = |c: char| {
        if c.is_ascii_alphanumeric() || c == '-' {
            c.to_ascii_lowercase()
        } else {
            '_'
        }
    };
    format!("header-{}", header.chars().map(plain).collect::<String>())
}

/// What the route's body is: lines of JSON, or the trigger's own `body` schema, else the shape the
/// steps' reads give the body; none without fields.
fn request_body(http: &blok_domain::HttpTrigger, shape: Option<&WorkflowShape>) -> Option<Value> {
    let mut body = plain_body(http, shape);
    if let Some(frames) = &http.frames {
        let messages = json!({ "schema": { "type": "string", "format": "binary" } });
        let body = body.get_or_insert_with(|| json!({ "required": true, "content": {} }));
        for kind in &frames.content_types {
            body["content"][kind.as_str()] = messages.clone();
        }
    }
    body
}

/// The one content type a body may have, when the trigger names one.
fn one_type(http: &blok_domain::HttpTrigger) -> Option<&str> {
    http.accept.as_deref().filter(|kind| *kind != "*/*")
}

fn plain_body(http: &blok_domain::HttpTrigger, shape: Option<&WorkflowShape>) -> Option<Value> {
    if http.lines.is_some() {
        return Some(json!({
            "required": true,
            "description": "One JSON value per line.",
            "content": { "application/x-ndjson": { "schema": { "type": "string" } } }
        }));
    }
    let inferred = || {
        shape
            .and_then(|s| s.request.properties.as_ref())
            .and_then(|p| p.get("body"))
    };
    let schema = http
        .body
        .as_ref()
        .or_else(inferred)
        .filter(|b| has_fields(b))?;
    Some(json!({
        "required": true,
        "content": { one_type(http).unwrap_or("application/json"): { "schema": schema } }
    }))
}

/// The answer: JSON, or the stream of a live or a streamed route.
fn success_content(http: &blok_domain::HttpTrigger, out: &JsonSchema) -> Value {
    let text = json!({ "schema": { "type": "string" } });
    match http.stream.as_ref().map(|stream| stream.format) {
        Some(blok_domain::StreamAs::Sse) => return json!({ "text/event-stream": text }),
        Some(blok_domain::StreamAs::Ndjson) => return json!({ "application/x-ndjson": text }),
        None => {}
    }
    match http.live.as_ref().map(|live| live.format) {
        Some(blok_domain::LiveAs::Sse) => json!({ "text/event-stream": text }),
        Some(blok_domain::LiveAs::Ndjson) => json!({ "application/x-ndjson": text }),
        Some(blok_domain::LiveAs::Answer) | None => {
            json!({ "application/json": { "schema": out } })
        }
    }
}

fn build_operation(
    id: &str,
    wf: &Workflow,
    http: &blok_domain::HttpTrigger,
    shape: Option<&WorkflowShape>,
    requires_auth: bool,
) -> Value {
    let mut op = Map::new();
    op.insert("operationId".to_owned(), Value::String(id.to_owned()));
    op.insert("summary".to_owned(), Value::String(wf.name.clone()));
    if let Some(desc) = &wf.description {
        op.insert("description".to_owned(), Value::String(desc.clone()));
    }

    let params = build_parameters(shape.map(|s| &s.request));
    if !params.is_empty() {
        op.insert("parameters".to_owned(), Value::Array(params));
    }

    if let Some(body) = request_body(http, shape) {
        op.insert("requestBody".to_owned(), body);
    }

    let mut responses = Map::new();
    let success = http.status.unwrap_or(200).to_string();
    let out_schema = shape
        .and_then(|s| s.output.as_ref())
        .cloned()
        .unwrap_or_else(JsonSchema::any);
    let ok = json!({
        "description": "Success",
        "content": success_content(http, &out_schema),
        "headers": wf.response.as_ref().map_or_else(|| json!({}), response_headers)
    });
    responses.insert(success, ok);
    for (code, status) in &http.errors {
        let key = status.to_string();
        if let Some(existing) = responses.get_mut(&key)
            && let Some(desc) = existing.get("description").and_then(Value::as_str)
        {
            let merged = format!("{desc}, {code}");
            existing["description"] = Value::String(merged);
        } else {
            responses.insert(
                key,
                json!({
                    "description": code,
                    "content": { "application/json": { "schema": error_response_schema() } }
                }),
            );
        }
    }
    if requires_auth {
        let header = http.auth.as_ref().and_then(|a| a.header.as_ref());
        let by_header = header.map(|header| json!({ (header_scheme(header)): [] }));
        let ways: Vec<Value> = by_header
            .into_iter()
            .chain([json!({ "bearerAuth": [] })])
            .collect();
        op.insert("security".to_owned(), Value::Array(ways));
        responses
            .entry("401".to_owned())
            .or_insert_with(|| json!({ "description": "Unauthenticated" }));
        responses
            .entry("403".to_owned())
            .or_insert_with(|| json!({ "description": "Forbidden" }));
    }
    op.insert("responses".to_owned(), Value::Object(responses));
    document_guards(http, &mut op);
    Value::Object(op)
}

/// The header and answers that `idempotency` and `rateLimit` add to a route (ADR 0028).
/// The headers a workflow's `response` sets, cookies as `Set-Cookie`.
fn response_headers(response: &blok_domain::HttpResponse) -> Value {
    let cookies = (!response.cookies.is_empty()).then_some("Set-Cookie");
    let names = response.headers.keys().map(String::as_str).chain(cookies);
    let doc: Map<String, Value> = names
        .map(|name| (name.to_owned(), json!({ "schema": { "type": "string" } })))
        .collect();
    Value::Object(doc)
}

fn document_guards(http: &blok_domain::HttpTrigger, op: &mut Map<String, Value>) {
    let mut answers: Vec<(&str, String)> = Vec::new();
    if let Some(idem) = &http.idempotency {
        let header = json!({
            "name": "Idempotency-Key",
            "in": "header",
            "required": idem.required,
            "description": "Names the request: a retry with the same key gets the first answer back.",
            "schema": { "type": "string", "minLength": 1, "maxLength": 255 }
        });
        match op.get_mut("parameters").and_then(Value::as_array_mut) {
            Some(list) => list.push(header),
            None => drop(op.insert("parameters".to_owned(), json!([header]))),
        }
        answers.push((
            "409",
            "The first request with this Idempotency-Key has not finished".to_owned(),
        ));
        answers.push((
            "422",
            "This Idempotency-Key was sent with a different request".to_owned(),
        ));
    }
    if let Some(kind) = one_type(http) {
        answers.push(("415", format!("The body is not of type {kind}")));
    }
    if http.rate_limit.is_some() {
        answers.push(("429", "Too many requests; see Retry-After".to_owned()));
    }
    if let Some(responses) = op.get_mut("responses").and_then(Value::as_object_mut) {
        for (status, why) in answers {
            responses
                .entry(status.to_owned())
                .or_insert_with(|| json!({ "description": why }));
        }
    }
}

fn build_parameters(request: Option<&JsonSchema>) -> Vec<Value> {
    let Some(props) = request.and_then(|r| r.properties.as_ref()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (part, location) in [
        ("params", "path"),
        ("query", "query"),
        ("headers", "header"),
    ] {
        let Some(section) = props.get(part) else {
            continue;
        };
        let Some(fields) = &section.properties else {
            continue;
        };
        let req = section.required.as_deref().unwrap_or(&[]);
        for (name, schema) in fields {
            let is_required = location == "path" || req.iter().any(|r| r == name);
            out.push(json!({
                "name": name,
                "in": location,
                "required": is_required,
                "schema": schema,
            }));
        }
    }
    out
}

fn has_fields(schema: &JsonSchema) -> bool {
    schema
        .properties
        .as_ref()
        .is_some_and(|props| !props.is_empty())
        || schema.schema_type.is_some()
}

fn error_response_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "error": { "type": "string" },
            "message": { "type": "string" },
            "node": { "type": "string" }
        },
        "required": ["error", "message"]
    })
}

fn express_to_openapi_path(path: &str) -> String {
    path.split('/')
        .map(|seg| {
            seg.strip_prefix([':', '*'])
                .map_or_else(|| seg.to_owned(), |name| format!("{{{name}}}"))
        })
        .collect::<Vec<_>>()
        .join("/")
}
