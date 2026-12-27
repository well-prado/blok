//! The triggers of services that call an address when something happens: a small route checks the
//! service's signature and starts the workflow as a run of its own. n8n gave the address to the
//! service by itself; here a person does.
use serde_json::{Value, json};

use super::export::{Node, Workflow};
use super::js::literal;
use super::made::Arg;
use super::messages::{Door, LATER, address, door};
use super::triggers::{Start, start};

/// A service whose calls a ready Node of the catalog knows.
struct Signed {
    kind: &'static str,
    /// Its connection, and its part of the address.
    app: &'static str,
    /// The header with the signature, and the input that takes it.
    signature: (&'static str, &'static str),
    /// The input that takes the raw body.
    body: &'static str,
    /// More inputs of the Node.
    more: &'static [(&'static str, &'static str)],
    /// One more header the workflow reads.
    header: Option<&'static str>,
    /// Where the service asks for the address, and the secret the connection needs.
    ask: &'static str,
}

const SIGNED: &[Signed] = &[
    Signed {
        kind: "githubTrigger",
        app: "github",
        signature: ("x-hub-signature-256", "signature"),
        body: "payload",
        more: &[],
        header: Some("x-github-event"),
        ask: "in the repository's Settings, Webhooks, as application/json",
    },
    Signed {
        kind: "shopifyTrigger",
        app: "shopify",
        signature: ("x-shopify-hmac-sha256", "signature"),
        body: "body",
        more: &[],
        header: Some("x-shopify-topic"),
        ask: "in the shop's Settings, Notifications, Webhooks",
    },
    Signed {
        kind: "calendlyTrigger",
        app: "calendly",
        signature: ("calendly-webhook-signature", "signature"),
        body: "body",
        more: &[],
        header: None,
        ask: "with a webhook subscription of its API",
    },
    Signed {
        kind: "clickUpTrigger",
        app: "clickup",
        signature: ("x-signature", "signature"),
        body: "body",
        more: &[],
        header: None,
        ask: "with a webhook of its API",
    },
    Signed {
        kind: "linearTrigger",
        app: "linear",
        signature: ("linear-signature", "signature"),
        body: "body",
        more: &[],
        header: None,
        ask: "in Settings, API, Webhooks",
    },
    Signed {
        kind: "typeformTrigger",
        app: "typeform",
        signature: ("typeform-signature", "signature"),
        body: "body",
        more: &[],
        header: None,
        ask: "in the form's Connect, Webhooks",
    },
    Signed {
        kind: "stripeTrigger",
        app: "stripe",
        signature: ("stripe-signature", "signature"),
        body: "payload",
        more: &[],
        header: None,
        ask: "in Developers, Webhooks",
    },
    Signed {
        kind: "hubspotTrigger",
        app: "hubspot",
        signature: ("x-hubspot-signature-v3", "signature"),
        body: "body",
        more: &[(
            "timestamp",
            "${request.headers.x-hubspot-request-timestamp}",
        )],
        header: None,
        ask: "in the app's Webhooks",
    },
];

/// The services that sign nothing: who knows the address can start the workflow, as in n8n.
const UNSIGNED: &[(&str, &str, &str)] = &[
    (
        "pipedriveTrigger",
        "pipedrive",
        "in Tools and apps, Webhooks",
    ),
    ("postmarkTrigger", "postmark", "in the server's Webhooks"),
    ("gumroadTrigger", "gumroad", "in Settings, Advanced, Ping"),
    (
        "jotFormTrigger",
        "jotform",
        "in the form's Settings, Integrations, WebHooks",
    ),
];

pub(super) fn translate(wf: &Workflow, node: &Node) -> Option<Start> {
    let signed = SIGNED.iter().find(|s| s.kind == node.kind);
    let unsigned = UNSIGNED.iter().find(|(kind, ..)| *kind == node.kind);
    let (app, ask) = match (signed, unsigned) {
        (Some(of), _) => (of.app, of.ask),
        (_, Some((_, app, ask))) => (*app, *ask),
        _ => return None,
    };
    let mut inputs = json!({ "body": "${request.body}" });
    let asks = app == "jotform" && node.param("resolveData") != &json!(false);
    let form = node.word("form");
    let named = !form.is_empty() && !form.starts_with('=');
    if asks && named {
        inputs["questions"] = json!("${questions.body.content}");
    }
    let mut made = start(None, "{}", inputs);
    if asks && named {
        questions(form, &mut made);
    } else if asks {
        made.missing
            .push("the workflow does not say its \"form\"".to_owned());
    }
    let body = items(node, app);
    made.code.js.ours(&body, &super::service::helpers());
    made.code.args = vec![Arg::Plain(format!("(input) => {body}"))];
    let mut path = address(wf, node, app);
    if signed.is_none() && !node.hook.is_empty() {
        path = format!("{path}/{}", node.hook);
    }
    let (mut steps, header) = match signed {
        Some(of) => (check(of, &path), of.header),
        None => (Vec::new(), None),
    };
    let sent = match header {
        Some(name) => {
            json!({ "body": "${request.body}", "about": format!("${{request.headers.{name}}}") })
        }
        None => json!({ "body": "${request.body}" }),
    };
    steps.push(json!({ "name": "run", "node": "run/start@1",
        "inputs": { "workflow": "SELF", "wait": false, "input": sent } }));
    let errors = match signed {
        Some(_) => json!({ "invalid_signature": 401, "invalid_input": 400 }),
        None => json!({}),
    };
    made.doors = vec![Door {
        suffix: "called",
        about: "The service's call when something happens: checks who called and starts the workflow, so that the service has its answer in time.",
        trigger: door("POST", &path, &errors),
        steps: Value::Array(steps),
        result: json!({ "received": true }),
    }];
    made.review
        .extend(notes(node, ask, &path, signed.is_some()));
    if signed.is_some() {
        made.nodes.push(format!("{app}/verify-webhook@1"));
        made.connections.push((app.to_owned(), app.to_owned()));
    }
    Some(made)
}

/// The step that checks the signature.
fn check(of: &Signed, path: &str) -> Vec<Value> {
    let (header, input) = of.signature;
    let mut inputs = json!({
        input: format!("${{request.headers.{header}}}"), of.body: "${request.rawBody}"
    });
    for (name, given) in of.more {
        inputs[*name] = json!(given);
    }
    if of.app == "hubspot" {
        inputs["url"] = json!(format!("${{env.BLOK_PUBLIC_APP_URL}}{path}"));
    }
    vec![
        json!({ "name": "signed", "node": format!("{}/verify-webhook@1", of.app),
        "connect": { of.app: of.app }, "inputs": inputs }),
    ]
}

/// Jotform's call names a question by its number: what each one asks comes from its API.
fn questions(form: &str, made: &mut Start) {
    made.before.push(json!({ "name": "questions", "node": "http/request@1",
        "connect": { "auth": "jotform-key" },
        "inputs": { "method": "GET", "url": format!("https://api.jotform.com/form/{form}/questions") } }));
    made.connections
        .push(("auth".to_owned(), "jotform-key".to_owned()));
    made.review.push(
        "the texts of the form's questions come from Jotform's API: the connection jotform-key holds \"APIKEY\": \"<your key>\"".to_owned(),
    );
}

/// The items of one call, in JavaScript about `input.body`: `{ body, about }`.
fn items(node: &Node, app: &str) -> String {
    let body = "input.body?.body";
    let wanted = |given: &Value, by: &str| match given.as_array() {
        Some(all) if !all.is_empty() && !all.contains(&json!("*")) => {
            format!(".filter((e) => {}.includes({by}))", json!(all))
        }
        _ => String::new(),
    };
    match app {
        "github" => {
            let only = wanted(node.param("events"), "input.body?.about");
            format!(
                "[{{ body: {body}, headers: {{ \"x-github-event\": input.body?.about }}, query: {{}} }}]{only}"
            )
        }
        "shopify" => match node.word("topic") {
            "" => format!("[{body}]"),
            topic => format!(
                "[{body}].filter(() => input.body?.about === {})",
                literal(topic)
            ),
        },
        "calendly" | "clickup" => format!("[{body}]{}", wanted(node.param("events"), "e?.event")),
        "stripe" => format!("[{body}]{}", wanted(node.param("events"), "e?.type")),
        "linear" => {
            let only = wanted(node.param("resources"), "String(e?.type).toLowerCase()");
            format!("[{body}]{only}")
        }
        "typeform" => format!(
            "[formSaid({body}, {}, {})]",
            node.param("simplifyAnswers") != &json!(false),
            node.param("onlyAnswers") != &json!(false)
        ),
        "hubspot" => format!("happened({body}, [{}])", events(node).join(", ")),
        "pipedrive" => format!("[{body}]{}", kinds(node)),
        "jotform" => format!(
            "[submitted({body}, {}, input.questions)]",
            node.param("onlyAnswers") != &json!(false)
        ),
        _ => format!("[{body}]"),
    }
}

/// What `HubSpot` was asked to tell: the event, or the event and the property.
fn events(node: &Node) -> Vec<String> {
    let all = node.param("eventsUi.eventValues").as_array();
    let one = |event: &Value| {
        let name = event["name"].as_str().unwrap_or("contact.creation");
        let property = event["property"].as_str();
        let property = property.or_else(|| node.param("property").as_str());
        match property.filter(|_| name.ends_with("propertyChange")) {
            Some(property) => json!([name, property]).to_string(),
            None => json!([name]).to_string(),
        }
    };
    all.into_iter().flatten().map(one).collect()
}

/// The calls Pipedrive was asked for. The second version of its webhooks says create, change and
/// delete; the first added, updated and deleted.
fn kinds(node: &Node) -> String {
    let words = match node.word("action") {
        "" | "*" | "all" => None,
        "create" | "added" => Some(json!(["create", "added"])),
        "change" | "updated" => Some(json!(["change", "updated"])),
        other => Some(json!([other, "deleted"])),
    };
    let mut only = String::new();
    if let Some(all) = words {
        only = format!(".filter((e) => {all}.includes(e?.meta?.action))");
    }
    let of = [node.word("entity"), node.word("object")]
        .into_iter()
        .find(|w| !matches!(*w, "" | "*" | "all"));
    if let Some(of) = of {
        let of = literal(of);
        let of = format!(".filter((e) => (e?.meta?.entity ?? e?.meta?.object) === {of})");
        only.push_str(&of);
    }
    only
}

fn notes(node: &Node, ask: &str, path: &str, signed: bool) -> Vec<String> {
    let mut all = vec![format!(
        "give the service the address {path} {ask}{}; n8n did it by itself",
        if signed {
            ", and its signing secret to the connection, as webhookSecret (HubSpot: clientSecret)"
        } else {
            ". It signs nothing, so who knows the address can start this workflow, as in n8n"
        }
    )];
    if node.kind == "hubspotTrigger" {
        all.push(
            "HubSpot signs the address too: set BLOK_PUBLIC_APP_URL to the app's address"
                .to_owned(),
        );
    }
    all.push(LATER.to_owned());
    all
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::super::export::read;
    use super::translate;

    #[test]
    fn a_jotform_that_names_no_form_asks_for_no_questions() {
        let of = |parameters: serde_json::Value| {
            let export = json!({ "name": "t", "connections": {}, "nodes": [
                { "name": "Sent", "type": "n8n-nodes-base.jotFormTrigger", "typeVersion": 1, "parameters": parameters }
            ] });
            let wf = read(&export, "t").unwrap();
            translate(&wf, &wf.nodes[0]).unwrap()
        };
        let named = of(json!({ "form": "123" }));
        assert_eq!((named.before.len(), named.missing.len()), (1, 0));
        assert_eq!(named.inputs["questions"], "${questions.body.content}");
        let empty = of(json!({}));
        assert_eq!((empty.before.len(), empty.missing.len()), (0, 1));
        assert!(empty.inputs.get("questions").is_none());
    }
}
