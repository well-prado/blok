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
    let mut headers = pairs(node, &mut js, &HEADERS);
    if let Some(query) = pairs(node, &mut js, &QUERY) {
        fields.push(("query", query));
    }
    if let Some((field, files)) = files(node, &mut js) {
        fields.push((field, files));
    } else if let Some((body, kind)) = body(node, &mut js)? {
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
    if format_of(node) == "file" {
        fields.push(("answerAs", "\"file\"".to_owned()));
    }
    let connect = connection(node, &mut review)?;
    if in_address(credential(node)) {
        fields.push(("queryAuth", "[\"key\"]".to_owned()));
    }
    options(node, &mut review);
    let pages = super::paging::translate(node, &mut review)?;
    if pages.is_some() {
        super::paging::make_room(node, &mut fields);
    }
    let names = fields.iter().map(|(name, _)| (*name).to_owned()).collect();
    let parts: Vec<String> = fields
        .iter()
        .map(|(name, code)| format!("{name}: {code}"))
        .collect();
    // The item it arrived with goes on beside the file.
    let keep = (format_of(node) == "file").then(|| {
        js.scope.extend(["$json", "$binary"].map(str::to_owned));
        "{ from: { json: $json, binary: $binary } }"
    });
    let mut request = wrap("{ ", &parts, " }");
    if pages.is_some() {
        request = super::paging::asked(node, &request, &mut js);
    }
    let body = given(&request, keep);
    let prepare = Code::new("prepare", vec![Arg::Scoped(body)], js);
    let call = Call {
        node: "http/request@1".to_owned(),
        fields: names,
        connect,
        retries: node.retries,
        // Between pages, an error always stops n8n.
        catches: pages.is_none() && node.is_on("options.response.response.neverError"),
        pages,
        ..Call::default()
    };
    let after = answer(node, &call);
    Ok(Made {
        became: "http/request@1".to_owned(),
        review,
        ..service(prepare, call, after)
    })
}

/// The items made from the answer.
fn answer(node: &Node, call: &Call) -> Code {
    let whole =
        node.is_on("options.response.response.fullResponse") || node.is_on("options.fullResponse");
    let mut js = Js::default();
    let body = if format_of(node) == "file" {
        js.helpers.insert("downloaded".to_owned());
        let name = match node.word("options.response.response.outputPropertyName") {
            "" => node.word("dataPropertyName"),
            name => name,
        };
        let name = if name.is_empty() { "data" } else { name };
        format!("downloaded(out, input, {}, {whole})", literal(name))
    } else if whole {
        js.helpers.insert("whole".to_owned());
        "whole(out)".to_owned()
    } else if format_of(node) == "text" || format_of(node) == "string" {
        js.helpers.insert("written".to_owned());
        let name = match node.word("options.response.response.outputPropertyName") {
            "" => "data",
            name => name,
        };
        format!("({{ {}: written(out.body) }})", key(name))
    } else if call.pages.is_some() {
        // The page after the last one, when a service answers it with an empty text or object.
        js.helpers.insert("isEmpty".to_owned());
        "isEmpty(out.body) ? [] : out.body".to_owned()
    } else {
        "out.body ?? {}".to_owned()
    };
    if call.pages.is_some() {
        return results(
            format!("out.answers.flatMap(({{ answer: out }}) => ({body}))"),
            js,
        );
    }
    let mut after = results(body, js);
    if call.catches {
        after.option("never", "true");
    }
    after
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

fn pairs(node: &Node, js: &mut Js, place: &Place) -> Option<String> {
    if node.version >= 3.0 && !node.is_on(place.on) {
        return None;
    }
    for path in [place.json, place.old_json] {
        let given = node.param(path);
        if !given.is_null() && given != "" && (path != place.json || by_json(node, place)) {
            return Some(object(given, js, place.what));
        }
    }
    for path in place.lists {
        let list = node.param(path).as_array().map_or(&[][..], Vec::as_slice);
        if list.is_empty() {
            continue;
        }
        let parts: Vec<String> = list
            .iter()
            .filter(|p| p["name"].as_str().is_some_and(|n| !n.is_empty()))
            .map(|p| format!("{}: {}", name_of(p, js), js.value(&p["value"])))
            .collect();
        return (!parts.is_empty()).then(|| wrap("{ ", &parts, " }"));
    }
    None
}

pub(super) fn name_of(pair: &Value, js: &mut Js) -> String {
    let name = pair["name"].as_str().unwrap_or_default();
    if name.starts_with('=') {
        format!("[{}]", js.value(&pair["name"]))
    } else {
        key(name)
    }
}

fn upload(name: &Value, js: &mut Js) -> String {
    js.scope.insert("$binary".to_owned());
    js.helpers.insert("upload".to_owned());
    format!("upload($binary, {})", js.value(name))
}

/// What it sends that is more than a text: a file as the whole body (`file`), or a form whose
/// fields may be files (`form`).
fn files(node: &Node, js: &mut Js) -> Option<(&'static str, String)> {
    if node.version < 3.0 {
        return old_files(node, js);
    }
    if !node.is_on(BODY.on) {
        return None;
    }
    if body_kind(node) == "binaryData" {
        return Some(("file", upload(node.param("inputDataFieldName"), js)));
    }
    let list = node.param(BODY.lists[0]).as_array();
    let list = list.filter(|_| body_kind(node) == MULTIPART)?;
    // A name given twice is sent twice.
    let mut parts: Vec<(String, Vec<String>)> = Vec::new();
    for p in list {
        let value = if p["parameterType"] == "formBinaryData" {
            upload(&p["inputDataFieldName"], js)
        } else {
            js.helpers.insert("written".to_owned());
            format!("written({})", js.value(&p["value"]))
        };
        let name = name_of(p, js);
        match parts.iter_mut().find(|(n, _)| *n == name) {
            Some((_, values)) => values.push(value),
            None => parts.push((name, vec![value])),
        }
    }
    let one = |(name, values): (String, Vec<String>)| match &values[..] {
        [value] => format!("{name}: {value}"),
        values => format!("{name}: [{}]", values.join(", ")),
    };
    let parts: Vec<String> = parts.into_iter().map(one).collect();
    (!parts.is_empty()).then(|| ("form", wrap("{ ", &parts, " }")))
}

/// Before version 3: `data`, or `field:data` for each file of a form.
fn old_files(node: &Node, js: &mut Js) -> Option<(&'static str, String)> {
    let form = body_kind(node) == MULTIPART;
    let sends = node.is_on("sendBinaryData") && node.is_on("jsonParameters");
    if !form && !sends {
        return None;
    }
    let name = match node.word("binaryPropertyName") {
        "" => "data",
        name => name,
    };
    if !form {
        return Some(("file", upload(&name.into(), js)));
    }
    let texts = pairs(node, js, &BODY);
    let mut parts: Vec<String> = texts.into_iter().map(|t| format!("...{t}")).collect();
    for one in name.split(',').filter(|_| sends) {
        let one = one.trim();
        let (field, file) = one.split_once(':').unwrap_or((one, one));
        parts.push(format!("{}: {}", key(field), upload(&file.into(), js)));
    }
    (!parts.is_empty()).then(|| ("form", wrap("{ ", &parts, " }")))
}

const MULTIPART: &str = "multipart-form-data";

fn body_kind(node: &Node) -> &str {
    ["contentType", "bodyContentType", "options.bodyContentType"]
        .into_iter()
        // An expression with nothing to work out: `=json`.
        .map(|path| node.word(path).trim_start_matches('='))
        .find(|kind| !kind.is_empty())
        .unwrap_or_default()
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
    match body_kind(node) {
        "" | "json" => Ok(pairs(node, js, &BODY).map(|b| (paths(node, b, js), None))),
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
            let Some(fields) = pairs(node, js, &BODY) else {
                return Ok(None);
            };
            js.ours("form", ITEMS);
            let kind = literal("application/x-www-form-urlencoded");
            Ok(Some((format!("form.urlencoded({fields})"), Some(kind))))
        }
        other => Err(format!("it sends a body of the kind \"{other}\"")),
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

/// The kind of credential it signs in with; empty without one.
fn credential(node: &Node) -> &str {
    match node.word("authentication") {
        "none" => "",
        "genericCredentialType" => node.word("genericAuthType"),
        "predefinedCredentialType" => node.word("nodeCredentialType"),
        old => old,
    }
}

/// The key goes in the address (`?key=...`).
fn in_address(kind: &str) -> bool {
    matches!(kind, "httpQueryAuth" | "queryAuth")
}

/// The connection its credential becomes. Its fields are sent as headers, but one in `queryAuth`.
fn connection(node: &Node, review: &mut Vec<String>) -> Result<Vec<(String, String)>, String> {
    let kind = credential(node);
    if kind.is_empty() {
        return Ok(Vec::new());
    }
    if matches!(kind, "httpDigestAuth" | "digestAuth") {
        return Err(format!("it signs in with {kind}"));
    }
    let found = node
        .credentials
        .iter()
        .find(|(k, _)| k == kind)
        .or_else(|| node.credentials.first());
    let label = found.map_or(kind, |(_, name)| name.as_str());
    let slug = super::export::slug(label, "service");
    let of_old = node.word("authentication") == kind;
    if in_address(kind) {
        review.push(format!(
            "its key goes in the address: the file does not say the parameter's name, so the connection \"{slug}\" has it in the field \"key\"; when the service calls it something else, rename it there and in `queryAuth`"
        ));
    } else if kind == "httpCustomAuth" {
        review.push(format!(
            "the connection \"{slug}\" holds the headers of its Custom Auth, one field each; a key that goes in the address needs `queryAuth` as well, and one in the body has to be written"
        ));
    } else if !of_old && !kind.starts_with("http") {
        review.push(format!(
            "the connection \"{slug}\" holds the headers this service signs in with ({kind} in n8n)"
        ));
    }
    Ok(vec![("auth".to_owned(), slug)])
}

fn options(node: &Node, review: &mut Vec<String>) {
    if !node.param("options.batching").is_null() {
        review.push("the pause between groups of calls was left out".to_owned());
    }
    for path in ["options.proxy", "options.allowUnauthorizedCerts"] {
        if !matches!(node.param(path), Value::Null | Value::Bool(false)) {
            review.push(format!("not carried over: {path}"));
        }
    }
}
