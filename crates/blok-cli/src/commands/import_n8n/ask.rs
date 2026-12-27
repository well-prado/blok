//! "Send and wait for a response": the step that asks a person becomes `workflows/approvals/ask@1`,
//! of the block `@blok/approvals`, which keeps the question and lets the run sleep meanwhile.
use serde_json::Value;

use super::export::Node;
use super::js::{Js, wrap};
use super::made::{Arg, Call, Code, Made, with_params};
use super::service::{helpers, picked, results, service};

pub(super) const ASK: &str = "workflows/approvals/ask@1";

/// What `workflows/approvals/ask@1` takes from this step.
const FIELDS: &[&str] = &[
    "title",
    "details",
    "kind",
    "form",
    "approvers",
    "channels",
    "expiresIn",
];

pub(super) fn is_question(node: &Node) -> bool {
    node.word("operation") == "sendAndWait"
}

/// The channel a service's step asks on, and the parameter with the person's address.
fn channel(node: &Node) -> Result<(&'static str, &'static str), String> {
    match node.kind.as_str() {
        "gmail" => Ok(("email", "sendTo")),
        "emailSend" => Ok(("email", "toEmail")),
        "microsoftOutlook" => Ok(("email", "toRecipients")),
        "telegram" => Ok(("telegram", "chatId")),
        "whatsApp" => Ok(("whatsapp", "recipientPhoneNumber")),
        "slack" if node.word("select") == "user" || !node.param("user").is_null() => {
            Ok(("slack", "user"))
        }
        "slack" => Ok(("slack", "channelId")),
        other => Err(format!(
            "it asks on {other}, where {ASK} has no channel yet: ask by email, Slack, Telegram or WhatsApp"
        )),
    }
}

pub(super) fn translate(node: &Node) -> Result<Made, String> {
    let (channel, to) = channel(node)?;
    let kind = match node.word("responseType") {
        "" | "approval" => "decision",
        "freeText" => "text",
        "customForm" => "form",
        other => return Err(format!("an answer of the kind \"{other}\"")),
    };
    let mut js = Js::default();
    let mut review = Vec::new();
    let mut parts = vec![
        format!("channel: \"{channel}\""),
        format!("kind: \"{kind}\""),
        format!("message: {}", js.value(node.param("message"))),
    ];
    let address = node.param(to);
    let address = if address["__rl"] == Value::Bool(true) {
        picked(to, address, &mut js, &mut review)
    } else {
        js.value(address)
    };
    parts.push(format!("to: {address}"));
    if !node.param("subject").is_null() {
        parts.push(format!("subject: {}", js.value(node.param("subject"))));
    }
    let limit = node.param("options.limitWaitTime.values");
    if !limit.is_null() {
        parts.push(format!("limit: {}", js.value(limit)));
    }
    if kind == "form" {
        parts.push(format!("fields: {}", fields(node, &mut js)?));
    }
    notes(channel, node, &mut review);
    js.scope.insert("arrived".to_owned());
    js.helpers.insert("question".to_owned());
    let body = with_params(&wrap("{ ", &parts, " }"), "question(p, arrived)");
    let mut prepare = Code::new("prepare", vec![Arg::Block(body)], js);
    prepare.option("first", "true");
    let mut after = Js::default();
    after.ours("replied(out, input)", &helpers());
    let call = Call {
        node: ASK.to_owned(),
        fields: FIELDS.iter().map(|f| (*f).to_owned()).collect(),
        retries: node.retries,
        ..Call::default()
    };
    let made = service(
        prepare,
        call,
        results("replied(out, input)".to_owned(), after),
    );
    Ok(Made {
        became: format!("{ASK}, by {channel}"),
        review,
        asks_on: Some(channel),
        ..made
    })
}

/// The questions of a form written on the step.
fn fields(node: &Node, js: &mut Js) -> Result<String, String> {
    if node.word("defineForm") == "json" {
        return Ok(js.value(node.param("jsonOutput")));
    }
    let all = node.param("formFields.values");
    let of = |kind: &str| {
        let list = all.as_array().into_iter().flatten();
        list.filter(|f| f["fieldType"] == kind).count()
    };
    if of("file") > 0 {
        return Err("its form asks for a file, which @blok/approvals does not take".to_owned());
    }
    Ok(js.value(all))
}

fn notes(channel: &str, node: &Node, review: &mut Vec<String>) {
    review.push(match channel {
        "email" => "the question goes out by the block @blok/mail, with a link for the answer: give it a mail connection, and set BLOK_PUBLIC_APP_URL to the app's address".to_owned(),
        _ => format!("the question goes out by the catalog's recipe approvals-{channel}: its README says how the app hears the buttons. Set BLOK_PUBLIC_APP_URL to the app's address"),
    });
    if channel == "telegram" {
        review.push("in a group, anybody there may answer".to_owned());
    }
    let place = node.param("channelId");
    if channel == "slack" && !place.is_null() && node.param("user").is_null() {
        review.push("anybody in the channel may answer".to_owned());
        if place["mode"] == "name" {
            review.push("the channel came by its name: its buttons work only with its id (C...), which Slack shows in the channel's details".to_owned());
        }
    }
    if node.param("options.limitWaitTime.values").is_null() {
        review.push("n8n waits for ever; here the question closes after a year".to_owned());
    }
    let labels = ["approveLabel", "disapproveLabel"];
    let own = |l: &&str| !node.word(&format!("approvalOptions.values.{l}")).is_empty();
    if labels.iter().any(own) {
        review.push("its buttons say Approve and Refuse: the words are in templates/approvals/ and in the recipe".to_owned());
    }
}
