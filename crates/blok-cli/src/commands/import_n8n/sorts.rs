//! The steps that ask a model to sort a text (Text Classifier, Sentiment Analysis) or to make it
//! short (Summarization Chain). The answer has a shape the model is held to, so nothing is read
//! out of its words.
use serde_json::Value;

use super::ai::{Ask, asked, model};
use super::export::{Node, Workflow};
use super::js::{Js, literal};
use super::made::{Made, Shape};
use super::service::helpers;

/// The categories of a feeling, when the workflow names none.
const FEELINGS: &str = "Positive, Neutral, Negative";

pub(super) fn translate(wf: &Workflow, at: usize) -> Option<Result<Made, String>> {
    Some(match wf.nodes[at].kind.as_str() {
        "textClassifier" => classified(wf, at),
        "sentimentAnalysis" => felt(wf, at),
        "chainSummarization" => shortened(wf, at),
        _ => return None,
    })
}

/// One question to the model that hangs from the node.
fn ask(wf: &Workflow, at: usize, ask: &Ask, js: Js, items: &str) -> Result<Made, String> {
    let parts = wf.parts_of(at);
    let models = parts.get("ai_languageModel");
    let first = models
        .and_then(|m| m.first())
        .ok_or("no model hangs from it")?;
    let model = model(&wf.nodes[*first])?;
    let mut review = Vec::new();
    if models.is_some_and(|m| m.len() > 1) {
        review.push("the second model, for when the first one fails, was left out".to_owned());
    }
    let node = &wf.nodes[at];
    Ok(asked(node, &model, ask, js, items.to_owned(), review))
}

fn said(role: &str, content: &str) -> String {
    format!("{{ role: {}, content: {content} }}", literal(role))
}

/// The instructions, with the person's own in place of ours; `{categories}` is their list.
fn instructions(node: &Node, ours: &str, js: &mut Js) -> String {
    let own = node.param("options.systemPromptTemplate");
    let text = if own.is_null() {
        literal(ours)
    } else {
        js.value(own)
    };
    format!("naming({text}, names)")
}

/// Several outputs: each item says the ones it leaves by.
fn leaves_by(made: &mut Made, count: usize) {
    let outputs: Vec<String> = (0..count).map(|n| format!("out{n}")).collect();
    if let Shape::Service { results, .. } = &mut made.shape {
        results.outputs.clone_from(&outputs);
    }
    made.outputs = outputs;
}

/// An output for each category, and one more for what fits none.
fn classified(wf: &Workflow, at: usize) -> Result<Made, String> {
    let node = &wf.nodes[at];
    let all = node.param("categories.categories").as_array();
    let all = all
        .filter(|a| !a.is_empty())
        .ok_or("it names no category")?;
    let mut js = Js::default();
    let kinds: Vec<String> = all
        .iter()
        .map(|c| {
            let (name, about) = (js.value(&c["category"]), js.value(&c["description"]));
            format!("{{ name: {name}, about: {about} }}")
        })
        .collect();
    let many = node.is_on("options.multiClass");
    let ours = "Say which of these categories the text the user gives belongs to: {categories}.";
    let system = instructions(node, ours, &mut js);
    let text = js.value(node.param("inputText"));
    let question = Ask {
        messages: vec![
            said("system", &format!("{system} + sorting(kinds, {many})")),
            said("user", &format!("needed({text})")),
        ],
        schema: Some("sorted(names)".to_owned()),
        keep: Some("{ names, item: { json: $json, binary: $binary } }".to_owned()),
        first: Some(format!(
            "const kinds = [{}];\nconst names = kinds.map((k) => k.name);",
            kinds.join(", ")
        )),
    };
    js.ours("[naming, sorting, needed, sorted]", &helpers());
    let other = node.word("options.fallback") == "other";
    let items = format!("sortedInto(out, input, {many}, {other})");
    let mut made = ask(wf, at, &question, js, &items)?;
    leaves_by(&mut made, all.len() + usize::from(other));
    Ok(made)
}

/// An output for each feeling, and the item says which it is.
fn felt(wf: &Workflow, at: usize) -> Result<Made, String> {
    let node = &wf.nodes[at];
    let given = match node.word("options.categories") {
        "" => FEELINGS,
        own => own,
    };
    if given.starts_with('=') {
        return Err("its categories are only known when it runs".to_owned());
    }
    let names: Vec<&str> = given.split(',').map(str::trim).collect();
    let names: Vec<&str> = names.into_iter().filter(|n| !n.is_empty()).collect();
    let mut js = Js::default();
    let ours = "Say what feeling the text the user gives carries: one of {categories}.";
    let system = instructions(node, ours, &mut js);
    let input = node.param("inputText");
    if input.is_null() {
        return Err("it does not say which text to read".to_owned());
    }
    let text = js.value(input);
    let list: Vec<String> = names.iter().map(|n| literal(n)).collect();
    let question = Ask {
        messages: vec![
            said("system", &system),
            said("user", &format!("needed({text})")),
        ],
        schema: Some("feeling(names)".to_owned()),
        keep: Some("{ names, item: { json: $json, binary: $binary } }".to_owned()),
        first: Some(format!("const names = [{}];", list.join(", "))),
    };
    js.ours("[naming, needed, feeling]", &helpers());
    let detailed = node.is_on("options.includeDetailedResults");
    let mut made = ask(
        wf,
        at,
        &question,
        js,
        &format!("felt(out, input, {detailed})"),
    )?;
    leaves_by(&mut made, names.len());
    Ok(made)
}

/// A summary of each item's texts, or of the file it carries.
fn shortened(wf: &Workflow, at: usize) -> Result<Made, String> {
    let node = &wf.nodes[at];
    let parts = wf.parts_of(at);
    let loader = parts.get("ai_document").and_then(|p| p.first());
    let loader = loader.map(|at| &wf.nodes[*at]);
    let (binary, name) = match node.word("operationMode") {
        "" | "nodeInputJson" => (false, &Value::Null),
        "nodeInputBinary" => (true, node.param("options.binaryDataKey")),
        "documentLoader" => match loader {
            Some(l) if l.kind == "documentDefaultDataLoader" => {
                if l.word("jsonMode") == "expressionData" {
                    return Err("its document is written in the part that loads it".to_owned());
                }
                (l.word("dataType") == "binary", l.param("binaryDataKey"))
            }
            Some(l) => return Err(format!("its document comes from \"{}\"", l.kind)),
            None => return Err("no document hangs from it".to_owned()),
        },
        other => return Err(format!("it reads its text in the way \"{other}\"")),
    };
    let mut js = Js::default();
    let text = if binary {
        let name = if name.is_null() {
            literal("data")
        } else {
            js.value(name)
        };
        format!("textOf($binary, {name})")
    } else {
        "allTexts($json)".to_owned()
    };
    let of = "options.summarizationMethodAndPrompts.values";
    let how = node.param(&format!("{of}.summarizationMethod"));
    let refines = how == "refine";
    let own = ["prompt", "refineQuestionPrompt"]
        .map(|name| node.param(&format!("{of}.{name}")))
        .into_iter()
        .find(|v| !v.is_null());
    let prompt = match own {
        Some(own) => js.value(own),
        None => literal("Write a concise summary of this text, in its own language:\n\n{text}"),
    };
    let question = Ask {
        messages: vec![said("user", &format!("telling({prompt}, {text})"))],
        ..Ask::default()
    };
    js.ours("[telling, textOf, allTexts, $json, $binary]", &helpers());
    let field = if refines { "output_text" } else { "text" };
    let under = if node.version >= 2.1 {
        "output"
    } else {
        "response"
    };
    let items = format!("({{ {under}: {{ {field}: out.text }} }})");
    let mut made = ask(wf, at, &question, js, &items)?;
    if how != "stuff" {
        made.review.push("n8n cut the text in pieces and joined their summaries: here the model reads it whole, in one call. For a text larger than the model reads, cut it with text/chunk@1".to_owned());
    }
    if binary {
        made.review.push(
            "it reads a file of text: a PDF goes first through pdf/extract-text@1".to_owned(),
        );
    }
    made.parts = wf.under(at);
    Ok(made)
}
