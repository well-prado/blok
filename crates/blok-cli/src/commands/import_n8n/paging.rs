//! An HTTP Request that follows the pages of the answer: a workflow that asks for one page after
//! the other, and one handler that says what each page changes in the request and which is the last.
use serde_json::{Value, json};

use super::export::Node;
use super::flow::Flow;
use super::http::name_of;
use super::js::{Js, wrap};
use super::made::{Arg, Call, Code};

/// With no limit of its own, a request that still has pages after these many stops the run.
const MOST_PAGES: usize = 1000;

const PAGES: &str = "options.pagination.pagination";

/// Whether a page changes a part of the request: `qs`, `headers` or `body`.
fn changes(node: &Node, part: &str) -> bool {
    let list = node.param(&format!("{PAGES}.parameters.parameters"));
    let mut list = list.as_array().into_iter().flatten();
    list.any(|one| one["type"].as_str().unwrap_or("qs") == part)
}

/// A page may add its own to each part of the request.
pub(super) fn make_room(node: &Node, fields: &mut Vec<(&'static str, String)>) {
    let mut room = |name: &'static str| {
        if !fields.iter().any(|(field, _)| *field == name) {
            fields.push((name, "{}".to_owned()));
        }
    };
    room("query");
    room("headers");
    if changes(node, "body") {
        room("body");
    }
}

/// What the pages of one item are asked with: the request, the item, and how many pages at most.
pub(super) fn asked(node: &Node, request: &str, js: &mut Js) -> String {
    js.scope.insert("$input".to_owned());
    js.helpers.insert("pageTurns".to_owned());
    let most = if node.is_on(&format!("{PAGES}.limitPagesFetched")) {
        js.value(node.param(&format!("{PAGES}.maxRequests")))
    } else {
        MOST_PAGES.to_string()
    };
    format!(
        "{{ request: {request}, item: {{ ...$input.item, from: $input.item.from }}, turns: pageTurns({most}) }}"
    )
}

/// What a page changes in the parameters, the headers and the body.
fn change(node: &Node, js: &mut Js) -> String {
    let list = node
        .param(&format!("{PAGES}.parameters.parameters"))
        .as_array();
    let list = list.map_or(&[][..], Vec::as_slice);
    let part = |name: &str| {
        let of_it = |one: &&Value| one["type"].as_str().unwrap_or("qs") == name;
        list.iter().filter(of_it).collect::<Vec<_>>()
    };
    let mut parts = Vec::new();
    for (name, field) in [("qs", "query"), ("headers", "headers"), ("body", "body")] {
        let own: Vec<String> = part(name)
            .into_iter()
            .map(|p| format!("{}: {}", name_of(p, js), js.value(&p["value"])))
            .collect();
        if !own.is_empty() {
            parts.push(format!("{field}: {}", wrap("{ ", &own, " }")));
        }
    }
    wrap("{ ", &parts, " }")
}

/// How it follows the pages of the answer: what each one changes in the request, and which is the
/// last.
pub(super) fn translate(
    node: &Node,
    review: &mut Vec<String>,
) -> Result<Option<Box<Code>>, String> {
    let of = |name: &str| node.param(&format!("{PAGES}.{name}"));
    let mode = of("paginationMode").as_str().unwrap_or_default();
    if node.param(PAGES).is_null() || mode == "off" {
        return Ok(None);
    }
    let mut js = Js::default();
    let by_address = mode == "responseContainsNextURL";
    let change = if by_address {
        format!("{{ url: {} }}", js.value(of("nextURL")))
    } else {
        change(node, &mut js)
    };
    let mut args = vec![Arg::Scoped(change)];
    let mut until = None;
    match of("paginationCompleteWhen").as_str().unwrap_or_default() {
        "" | "responseIsEmpty" => {}
        "other" => args.push(Arg::Scoped(js.value(of("completeExpression")))),
        "receiveSpecificStatusCodes" => {
            let given = of("statusCodesWhenComplete");
            let given = given
                .as_str()
                .map_or_else(|| given.to_string(), str::to_owned);
            let codes = given.split(',').map(|code| code.trim().parse::<u16>());
            let codes: Result<Vec<u16>, _> = codes.collect();
            let codes = codes.map_err(|_| format!("the pages end at the status \"{given}\""))?;
            until = Some(format!("{codes:?}"));
        }
        other => return Err(format!("the pages end when \"{other}\"")),
    }
    let mut code = Code::new("paged", args, js);
    if by_address {
        code.option("next", "true");
    }
    if let Some(until) = until {
        code.option("until", until);
    }
    if node.is_on(&format!("{PAGES}.limitPagesFetched")) {
        code.option("limited", "true");
    } else {
        review.push("each page of the answer is a call of its own; as the node has no limit of pages, it stops with an error after 1,000".to_owned());
    }
    if let Some(pause) = of("requestInterval").as_u64().filter(|ms| *ms > 0) {
        code.option("pause", pause.min(60_000).to_string());
    }
    code.input = Some(PAGED.to_vec());
    code.others = vec![
        ("requests", "array"),
        ("answer", "any"),
        ("more", "boolean"),
        ("same", "integer"),
    ];
    Ok(Some(Box::new(code)))
}

const PAGED: &[(&str, &str)] = &[
    ("items", "array"),
    ("request", "object"),
    ("page", "integer"),
    ("before", "any"),
    ("answers", "array"),
    ("errors", "array"),
    ("nodes", "object"),
    ("env", "object"),
];

fn body(name: &str) -> Value {
    json!(format!("${{request.body.{name}}}"))
}

impl Flow<'_> {
    /// The workflows of a request that follows the pages of the answer: one that asks for page after
    /// page until there is no more, and one that asks for a page. Gives the call of the first one.
    pub(super) fn follow(&mut self, slug: &str, call: Call, given: &Value) -> Call {
        let Some(pages) = &call.pages else {
            return call;
        };
        let mut read = json!({ "request": body("request"), "item": body("item") });
        for name in ["nodes", "env"]
            .iter()
            .filter(|name| !given[**name].is_null())
        {
            read[*name] = body(name);
        }
        let all = format!("{slug}-pages");
        let mut inputs = read.clone();
        inputs["page"] = json!("${item}");
        inputs["before"] = json!("${pages}");
        let steps = vec![json!({
            "name": "pages", "node": self.workflow_id(&format!("{slug}-page")), "each": body("turns"),
            "until": "${pages.more} == false", "inputs": inputs
        })];
        let about = format!("Every page of the answer to \"{slug}\".");
        self.write(
            &all,
            &about,
            None,
            steps,
            Some(json!({ "answers": "${pages}" })),
        );

        let until = pages.options.iter().any(|(name, _)| *name == "until");
        self.page(slug, &call, until, read);
        let same = ["nodes", "env"]
            .iter()
            .filter(|name| !given[**name].is_null());
        let same = same.map(|name| ((*name).to_owned(), given[*name].clone()));
        Call {
            node: self.workflow_id(&all),
            fields: ["request", "item", "turns"].map(str::to_owned).to_vec(),
            connect: Vec::new(),
            retries: None,
            same: same.collect(),
            ..call
        }
    }

    /// The workflow that asks for one page. `until`: a status of an error may end the pages.
    fn page(&mut self, slug: &str, call: &Call, until: bool, mut read: Value) {
        read["items"] = json!([[body("item")]]);
        if let Some(read) = read.as_object_mut() {
            read.remove("item");
        }
        read["page"] = body("page");
        read["before"] = body("before");
        let paging = format!("{slug}-paging");
        let ask = self.step("ask", &paging, &read);
        let fields = call
            .fields
            .iter()
            .map(|field| (field.clone(), json!(format!("${{item.{field}}}"))));
        let fields: serde_json::Map<String, Value> = fields.collect();
        let mut asks = json!({
            "name": "call", "node": call.node, "each": "${ask.requests}", "inputs": fields
        });
        if !call.connect.is_empty() {
            let named = call
                .connect
                .iter()
                .map(|(handle, name)| (handle.clone(), json!(name)));
            asks["connect"] = Value::Object(named.collect());
        }
        if let Some(retries) = call.retries {
            asks["retries"] = json!(retries);
        }
        read["answers"] = json!("${call}");
        if until {
            asks["catch"] = json!({ "as": "refused", "items": true });
            read["errors"] = json!("${refused}");
        }
        let said = self.step("said", &paging, &read);
        let about = format!("One page of the answer to \"{slug}\".");
        let result =
            json!({ "answer": "${said.answer}", "more": "${said.more}", "same": "${said.same}" });
        self.write(
            &format!("{slug}-page"),
            &about,
            None,
            vec![ask, asks, said],
            Some(result),
        );
    }
}
