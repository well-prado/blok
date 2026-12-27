//! HTTP Request: the built-in `http/request@1`, with the request made from n8n's fields.
use serde_json::Value;

use super::export::Node;
use super::js::{Js, key, literal, wrap};
use super::made::{Arg, Call, Code, ITEMS, Made};
use super::service::{given, results, service};

/// n8n waits five minutes for an answer.
const WAIT_MS: u64 = 300_000;

pub(super) fn translate(node: &Node) -> Result<Made, String> {
    let mut js = Js::default();
    let mut review = Vec::new();
    let mut fields = vec![
        ("method", method(node, &mut js)),
        ("url", js.value(node.param("url"))),
    ];
    let mut headers = pairs(node, &mut js, &HEADERS)?;
    if let Some(query) = pairs(node, &mut js, &QUERY)? {
        fields.push(("query", query));
    }
    if let Some((body, kind)) = body(node, &mut js)? {
        fields.push(("body", body));
        if let Some(kind) = kind {
            headers = Some(with_type(headers, &kind));
        }
    }
    if let Some(headers) = headers {
        fields.push(("headers", headers));
    }
    let wait = node.param("options.timeout").as_u64().unwrap_or(WAIT_MS);
    fields.push(("timeoutMs", wait.to_string()));
    let connect = connection(node, &mut review)?;
    options(node, &mut review)?;
    let names = fields.iter().map(|(name, _)| (*name).to_owned()).collect();
    let parts: Vec<String> = fields
        .iter()
        .map(|(name, code)| format!("{name}: {code}"))
        .collect();
    let body = given(&wrap("{ ", &parts, " }"), None);
    let prepare = Code::new("prepare", vec![Arg::Scoped(body)], js);
    let call = Call {
        node: "http/request@1".to_owned(),
        fields: names,
        connect,
        retries: node.retries,
        catches: node.is_on("options.response.response.neverError"),
    };
    let mut after = answer(node);
    if call.catches {
        after.option("never", "true");
    }
    Ok(Made {
        became: "http/request@1".to_owned(),
        review,
        ..service(prepare, call, after)
    })
}

/// The items made from the answer.
fn answer(node: &Node) -> Code {
    let whole =
        node.is_on("options.response.response.fullResponse") || node.is_on("options.fullResponse");
    let mut js = Js::default();
    let body = if whole {
        js.helpers.insert("whole".to_owned());
        "whole(out)".to_owned()
    } else if format_of(node) == "text" || format_of(node) == "string" {
        js.helpers.insert("written".to_owned());
        let name = match node.word("options.response.response.outputPropertyName") {
            "" => "data",
            name => name,
        };
        format!("({{ {}: written(out.body) }})", key(name))
    } else {
        "out.body ?? {}".to_owned()
    };
    results(body, js)
}

fn format_of(node: &Node) -> &str {
    match node.word("options.response.response.responseFormat") {
        "" => node.word("responseFormat"),
        format => format,
    }
}

fn method(node: &Node, js: &mut Js) -> String {
    let given = if node.version < 3.0 && node.param("method").is_null() {
        node.param("requestMethod")
    } else {
        node.param("method")
    };
    match given {
        Value::Null => "\"GET\"".to_owned(),
        given => js.value(given),
    }
}

/// Where a version keeps a list of names and values.
struct Place {
    on: &'static str,
    json: &'static str,
    lists: [&'static str; 2],
    old_json: &'static str,
    what: &'static str,
}

const HEADERS: Place = Place {
    on: "sendHeaders",
    json: "jsonHeaders",
    lists: [
        "headerParameters.parameters",
        "headerParametersUi.parameter",
    ],
    old_json: "headerParametersJson",
    what: "The headers",
};
const QUERY: Place = Place {
    on: "sendQuery",
    json: "jsonQuery",
    lists: ["queryParameters.parameters", "queryParametersUi.parameter"],
    old_json: "queryParametersJson",
    what: "The query",
};
const BODY: Place = Place {
    on: "sendBody",
    json: "jsonBody",
    lists: ["bodyParameters.parameters", "bodyParametersUi.parameter"],
    old_json: "bodyParametersJson",
    what: "The body",
};

fn pairs(node: &Node, js: &mut Js, place: &Place) -> Result<Option<String>, String> {
    if node.version >= 3.0 && !node.is_on(place.on) {
        return Ok(None);
    }
    for path in [place.json, place.old_json] {
        let given = node.param(path);
        if !given.is_null() && given != "" && (path != place.json || by_json(node, place)) {
            return Ok(Some(object(given, js, place.what)));
        }
    }
    for path in place.lists {
        let list = node.param(path).as_array().map_or(&[][..], Vec::as_slice);
        if list.is_empty() {
            continue;
        }
        if list.iter().any(|p| p["parameterType"] == "formBinaryData") {
            return Err(
                "it sends a file in a form, which http/request@1 does not do yet".to_owned(),
            );
        }
        let parts: Vec<String> = list
            .iter()
            .filter(|p| p["name"].as_str().is_some_and(|n| !n.is_empty()))
            .map(|p| {
                let name = p["name"].as_str().unwrap_or_default();
                let name = if name.starts_with('=') {
                    format!("[{}]", js.value(&p["name"]))
                } else {
                    key(name)
                };
                format!("{name}: {}", js.value(&p["value"]))
            })
            .collect();
        return Ok((!parts.is_empty()).then(|| wrap("{ ", &parts, " }")));
    }
    Ok(None)
}

fn by_json(node: &Node, place: &Place) -> bool {
    let how = match place.on {
        "sendHeaders" => "specifyHeaders",
        "sendQuery" => "specifyQuery",
        _ => "specifyBody",
    };
    node.word(how) == "json"
}

/// A JSON text of the author, written as an object when it has no expression.
fn object(given: &Value, js: &mut Js, what: &str) -> String {
    let fixed = given
        .as_str()
        .filter(|s| !s.starts_with('='))
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    if let Some(fixed) = fixed {
        return js.value(&fixed);
    }
    js.helpers.insert("json".to_owned());
    format!("json({}, {})", js.value(given), literal(what))
}

type Body = Option<(String, Option<String>)>;

fn body(node: &Node, js: &mut Js) -> Result<Body, String> {
    if node.version >= 3.0 && !node.is_on(BODY.on) {
        return Ok(None);
    }
    let kind = match node.word("contentType") {
        "" => node.word("bodyContentType"),
        kind => kind,
    };
    match kind {
        "" | "json" => Ok(pairs(node, js, &BODY)?.map(|b| (paths(node, b, js), None))),
        "raw" => {
            let given = js.value(node.param("body"));
            let kind = match node.word("rawContentType") {
                "" => "text/plain",
                kind => kind,
            };
            js.helpers.insert("written".to_owned());
            Ok(Some((format!("written({given})"), Some(literal(kind)))))
        }
        "form-urlencoded" => {
            if node.word("specifyBody") == "string" {
                let given = js.value(node.param("body"));
                return Ok(Some((
                    given,
                    Some(literal("application/x-www-form-urlencoded")),
                )));
            }
            let Some(fields) = pairs(node, js, &BODY)? else {
                return Ok(None);
            };
            js.ours("form", ITEMS);
            let kind = literal("application/x-www-form-urlencoded");
            Ok(Some((format!("form.urlencoded({fields})"), Some(kind))))
        }
        "multipart-form-data" => {
            let Some(fields) = pairs(node, js, &BODY)? else {
                return Ok(None);
            };
            js.ours("form", ITEMS);
            let kind = literal("multipart/form-data; boundary=blok-form");
            Ok(Some((
                format!("form.multipart({fields}, \"blok-form\")"),
                Some(kind),
            )))
        }
        _ => Err("it sends a file as the body, which http/request@1 does not do yet".to_owned()),
    }
}

/// A field named `customer.name` goes inside `customer`.
fn paths(node: &Node, body: String, js: &mut Js) -> String {
    let named = |p: &Value| p["name"].as_str().is_some_and(|n| n.contains(['.', '[']));
    let in_path = |path: &&str| {
        node.param(path)
            .as_array()
            .is_some_and(|l| l.iter().any(named))
    };
    if by_json(node, &BODY) || !BODY.lists.iter().any(in_path) {
        return body;
    }
    js.helpers.insert("nested".to_owned());
    format!("nested({body})")
}

fn with_type(headers: Option<String>, kind: &str) -> String {
    match headers {
        None => format!("{{ \"content-type\": {kind} }}"),
        Some(headers) => format!("{{ \"content-type\": {kind}, ...{headers} }}"),
    }
}

/// The connection its credential becomes. Its fields are sent as headers.
fn connection(node: &Node, review: &mut Vec<String>) -> Result<Vec<(String, String)>, String> {
    let (kind, name) = match node.word("authentication") {
        "" | "none" => return Ok(Vec::new()),
        "genericCredentialType" => (node.word("genericAuthType"), None),
        "predefinedCredentialType" => (node.word("nodeCredentialType"), None),
        old => (old, Some(old)),
    };
    if kind == "httpQueryAuth" || kind == "queryAuth" {
        return Err(
            "its key goes in the address: put it in a header if the service takes one, or write a Node with a connection"
                .to_owned(),
        );
    }
    if matches!(kind, "httpDigestAuth" | "digestAuth" | "httpCustomAuth") {
        return Err(format!("it signs in with {kind}"));
    }
    let found = node
        .credentials
        .iter()
        .find(|(k, _)| k == kind)
        .or_else(|| node.credentials.first());
    let label = found.map_or(kind, |(_, name)| name.as_str());
    let slug = super::export::slug(label, "service");
    if name.is_none() && !kind.starts_with("http") {
        review.push(format!(
            "the connection \"{slug}\" holds the headers this service signs in with ({kind} in n8n)"
        ));
    }
    Ok(vec![("auth".to_owned(), slug)])
}

fn options(node: &Node, review: &mut Vec<String>) -> Result<(), String> {
    if format_of(node) == "file" {
        return Err("it downloads a file, which http/request@1 gives as text only".to_owned());
    }
    let pages = node.word("options.pagination.pagination.paginationMode");
    if !matches!(pages, "" | "off") {
        return Err("it follows the pages of the answer by itself".to_owned());
    }
    if !node.param("options.batching").is_null() {
        review.push("the pause between groups of calls was left out".to_owned());
    }
    for path in ["options.proxy", "options.allowUnauthorizedCerts"] {
        if !matches!(node.param(path), Value::Null | Value::Bool(false)) {
            review.push(format!("not carried over: {path}"));
        }
    }
    Ok(())
}
