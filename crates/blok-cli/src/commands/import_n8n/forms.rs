//! n8n's forms: the page of a Form Trigger becomes the `form` of an http route (ADR 0080), and
//! a form's last page what the route answers.
use std::collections::BTreeSet;

use serde_json::{Map, Value, json};

use super::export::{Node, Workflow, free, slug};
use super::js::{Js, key, literal, wrap};
use super::made::{Arg, Code, Made, Shape};
use super::triggers::{Answer, Start, route, start};

/// n8n's own words after a form.
const DONE: &str = "{ title: \"Form Submitted\", text: \"Your response has been recorded\" }";

/// One question of a form.
struct Field {
    name: String,
    /// Its name in the items: n8n's words.
    label: String,
    /// How `filled` reads the answer back.
    kind: &'static str,
    schema: Value,
    required: bool,
    /// What the page says of it; none for a value nobody is asked.
    words: Option<Value>,
    /// The value of a field nobody fills.
    given: Option<Value>,
}

pub(super) fn trigger(wf: &Workflow, node: &Node) -> Start {
    let named = [node.word("path"), node.word("options.path")];
    let path = named
        .into_iter()
        .find(|p| !p.is_empty() && !p.starts_with('='));
    let own = format!("{}/{}", wf.slug, node.slug);
    let path = format!("/form/{}", path.unwrap_or(&own).trim_matches('/'));
    let (fields, missing) = match questions(node) {
        Ok(fields) => (fields, None),
        Err(why) => (Vec::new(), Some(why)),
    };
    let mut made = start(
        Some(page(node, &path, &fields)),
        &item(&fields),
        json!({ "body": "${request.body}" }),
    );
    made.missing.extend(missing);
    if fields.iter().all(|f| f.words.is_none()) {
        made.review.push("its form asks nothing, and a page of BLOK asks for something: the route takes a POST without one".to_owned());
        if let Some(http) = made
            .trigger
            .as_mut()
            .and_then(|t| t["http"].as_object_mut())
        {
            http.remove("form");
        }
    }
    if !matches!(node.word("authentication"), "" | "none") {
        if let Some(trigger) = &mut made.trigger {
            trigger["http"]["auth"] = json!({ "mode": "required" });
        }
        made.review.push("n8n asked for a password before the form: here it opens for who is signed in, so give the app a sign-in (blokctl add block @blok/auth)".to_owned());
    }
    if !node.param("options.customCss").is_null() {
        made.review.push(
            "its own CSS stays out: the page takes a color and a logo (blok.json defaults.form)"
                .to_owned(),
        );
    }
    made.answer = Answer::Http(ending(node));
    if super::pages::goes_on(wf, node) {
        super::pages::behind_a_door(node, &mut made);
    }
    made
}

/// What the page says once the form was sent and no step had a last page of its own.
pub(super) fn ending(node: &Node) -> String {
    let own = node.param("options.respondWithOptions.values");
    let said = [
        own["formSubmittedText"].as_str(),
        node.param("options.formSubmittedText").as_str(),
    ];
    let form = match own["redirectUrl"].as_str() {
        Some(url) if own["respondWith"] == "redirect" => {
            format!("{{ location: {} }}", literal(&address(url)))
        }
        _ => match said.into_iter().flatten().find(|s| !s.is_empty()) {
            Some(text) => format!("{{ title: \"Form Submitted\", text: {} }}", literal(text)),
            None => DONE.to_owned(),
        },
    };
    format!("{{ form: {form} }}")
}

/// What a Wait says once its form was sent: a text, over n8n's own words.
pub(super) fn closing_words(node: &Node) -> String {
    let own = node.param("options.respondWithOptions.values.formSubmittedText");
    let said = own.as_str().filter(|text| !text.is_empty());
    said.map_or("{}".to_owned(), |text| {
        format!("{{ text: {} }}", literal(text))
    })
}

/// An address as n8n opens it: one without a scheme is of the web.
fn address(url: &str) -> String {
    if url.contains("://") || url.starts_with('/') {
        url.to_owned()
    } else {
        format!("https://{url}")
    }
}

/// The route, with the schema of what the form sends and the words of its page.
fn page(node: &Node, path: &str, fields: &[Field]) -> Value {
    let mut trigger = route("POST", path);
    let asked = || fields.iter().filter(|f| f.words.is_some());
    let all: Map<String, Value> = asked()
        .map(|f| (f.name.clone(), f.schema.clone()))
        .collect();
    let must: Vec<&str> = asked()
        .filter(|f| f.required)
        .map(|f| f.name.as_str())
        .collect();
    let mut body = json!({ "type": "object", "properties": all });
    if !must.is_empty() {
        body["required"] = json!(must);
    }
    trigger["http"]["body"] = body;
    let words: Vec<&Value> = fields.iter().filter_map(|f| f.words.as_ref()).collect();
    let title = plain(node.word("formTitle"));
    let title = if title.is_empty() {
        plain(&node.name)
    } else {
        title
    };
    let mut form = json!({
        "title": title,
        "done": { "title": "{{title}}", "text": "{{text}}" },
        "fields": words
    });
    for (field, given) in [
        ("intro", plain(node.word("formDescription"))),
        ("submit", plain(node.word("options.buttonLabel"))),
    ] {
        if !given.is_empty() {
            form[field] = json!(given);
        }
    }
    trigger["http"]["form"] = form;
    trigger
}

/// The first item, from what the person sent.
fn item(fields: &[Field]) -> String {
    let rows: Vec<String> = fields
        .iter()
        .map(|f| {
            let given = f
                .given
                .as_ref()
                .map(|v| format!(", {v}"))
                .unwrap_or_default();
            format!(
                "[{}, {}, \"{}\"{given}]",
                literal(&f.name),
                literal(&f.label),
                f.kind
            )
        })
        .collect();
    format!(
        "((made) => ({{ ...made, json: {{ ...made.json, submittedAt: new Date().toISOString(), formMode: \"production\" }} }}))(filled(input.body, {}))",
        wrap("[", &rows, "]")
    )
}

fn questions(node: &Node) -> Result<Vec<Field>, String> {
    let written;
    let mut list = node.param("formFields.values");
    if node.word("defineForm") == "json" {
        written = serde_json::from_str::<Value>(node.word("jsonOutput"))
            .map_err(|_| "the fields of its form are only known when it runs".to_owned())?;
        list = &written;
    }
    let mut taken = BTreeSet::new();
    let list = list.as_array().into_iter().flatten().enumerate();
    Ok(list
        .filter_map(|(at, f)| question(at, f, node.version, &mut taken))
        .collect())
}

fn question(at: usize, f: &Value, version: f64, taken: &mut BTreeSet<String>) -> Option<Field> {
    let text = |name: &str| f[name].as_str().unwrap_or("").to_owned();
    let kind = text("fieldType");
    let mut label = text("fieldName");
    if label.is_empty() {
        label = text(if kind == "html" {
            "elementName"
        } else {
            "fieldLabel"
        });
    }
    let field = |kind, given, words| Field {
        name: String::new(),
        label: label.clone(),
        kind,
        schema: Value::Null,
        required: false,
        words,
        given,
    };
    if kind == "html" || kind == "hiddenField" {
        let value = &f[if kind == "html" { "html" } else { "fieldValue" }];
        return (!label.is_empty()).then(|| field("given", Some(value.clone()), None));
    }
    let name = free(&slug(&label, &format!("field-{}", at + 1)), taken).replace('-', "_");
    let (kind, mut schema) = asked(f, &kind, version);
    if !f["defaultValue"].is_null() && f["defaultValue"] != "" && kind == "text" {
        schema["default"] = f["defaultValue"].clone();
    }
    let shown = text("fieldLabel");
    let shown = if shown.is_empty() { &label } else { &shown };
    let mut words = json!({ "name": name, "label": plain(shown) });
    let hint = text("placeholder");
    if !hint.is_empty() {
        words["help"] = json!(hint);
    }
    Some(Field {
        name,
        schema,
        required: f["requiredField"] == true,
        ..field(kind, None, Some(words))
    })
}

/// How an answer is read back, and its schema, which is also how the page asks for it.
fn asked(f: &Value, kind: &str, version: f64) -> (&'static str, Value) {
    let options: Vec<&str> = f["fieldOptions"]["values"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|o| o["option"].as_str())
        .collect();
    let one = json!({ "type": "string", "enum": options });
    let several = kind == "checkbox" || (f["multiselect"] == true && version < 2.3);
    match kind {
        "dropdown" | "radio" | "checkbox" if options.is_empty() => {
            ("text", json!({ "type": "string" }))
        }
        "dropdown" | "checkbox" if several => {
            let mut schema = json!({ "type": "array", "items": one });
            if f["requiredField"] == true {
                schema["minItems"] = json!(1);
            }
            ("list", schema)
        }
        "dropdown" => ("text", one),
        "radio" => ("one", one),
        "textarea" => ("text", json!({ "type": "string", "maxLength": 20_000 })),
        "number" => ("number", json!({ "type": "number" })),
        "email" | "date" | "password" => ("text", json!({ "type": "string", "format": kind })),
        "file" if f["multipleFiles"] == false => ("file", file(f)),
        "file" => {
            let mut schema = json!({ "type": "array", "items": file(f) });
            if f["requiredField"] == true {
                schema["minItems"] = json!(1);
            }
            ("files", schema)
        }
        _ => ("text", json!({ "type": "string" })),
    }
}

/// A file as the host hands it over, of the types n8n's field took.
fn file(f: &Value) -> Value {
    let text = json!({ "type": "string" });
    let mut schema = json!({
        "type": "object",
        "required": ["filename", "contentType", "size", "base64"],
        "properties": {
            "filename": text, "contentType": text, "size": { "type": "integer" }, "base64": text
        }
    });
    let given = f["acceptFileTypes"].as_str().unwrap_or("");
    let ends = given.split(',').map(str::trim).filter(|e| !e.is_empty());
    let types: Option<Vec<&[&str]>> = ends.map(types_of).collect();
    // One nobody knows here: the page takes every file, as the step will tell.
    if let Some(types) = types.map(|t| t.concat()).filter(|t| !t.is_empty()) {
        schema["properties"]["contentType"]["enum"] = json!(types);
    }
    schema
}

fn types_of(end: &str) -> Option<&'static [&'static str]> {
    Some(
        match end.trim_start_matches('.').to_ascii_lowercase().as_str() {
            "pdf" => &["application/pdf"],
            "png" => &["image/png"],
            "jpg" | "jpeg" => &["image/jpeg"],
            "webp" => &["image/webp"],
            "gif" => &["image/gif"],
            // Windows calls a CSV file a sheet.
            "csv" => &["text/csv", "application/vnd.ms-excel"],
            "txt" => &["text/plain"],
            "json" => &["application/json"],
            "docx" => &["application/vnd.openxmlformats-officedocument.wordprocessingml.document"],
            "xlsx" => &["application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"],
            "mp3" => &["audio/mpeg"],
            "mp4" => &["video/mp4"],
            _ => return None,
        },
    )
}

/// A text of n8n's page without its tags: BLOK's page shows a text as it is.
pub(super) fn plain(html: &str) -> String {
    let mut out = String::new();
    let mut tag = false;
    for c in html.trim_start_matches('=').chars() {
        match c {
            '<' => tag = true,
            '>' if tag => tag = false,
            c if !tag => out.push(c),
            _ => {}
        }
    }
    let lines = out.lines().map(str::trim).filter(|l| !l.is_empty());
    lines.collect::<Vec<_>>().join(" ")
}

/// The Form node: its last page is the route's answer, and the ones before it wait for theirs.
pub(super) fn translate(wf: &Workflow, node: &Node) -> Result<Made, String> {
    if node.word("operation") != "completion" {
        return super::pages::page(wf, node);
    }
    let mut js = Js::default();
    let body = match node.word("respondWith") {
        "" | "text" => {
            js.helpers.insert("plainText".to_owned());
            let title = js.value(node.param("completionTitle"));
            let text = js.value(node.param("completionMessage"));
            format!(
                "{{ status: 200, body: {{ title: plainText({title}), text: plainText({text}) }} }}"
            )
        }
        "showText" => {
            js.helpers.insert("written".to_owned());
            let page = js.value(node.param("responseText"));
            let kind = key("content-type");
            format!(
                "{{ status: 200, headers: {{ {kind}: \"text/html; charset=utf-8\" }}, rawText: written({page}) }}"
            )
        }
        "redirect" => {
            js.helpers.insert("written".to_owned());
            let url = js.value(node.param("redirectUrl"));
            format!("{{ status: 303, headers: {{ location: written({url}) }}, rawText: \"\" }}")
        }
        "returnBinary" => {
            js.helpers.insert("sentFile".to_owned());
            js.scope.insert("$binary".to_owned());
            let name = match node.word("inputDataFieldName") {
                "" => "data",
                name => name,
            };
            format!("sentFile($binary, {})", literal(name))
        }
        other => return Err(format!("a last page of the kind \"{other}\"")),
    };
    let mut code = Code::new("respond", vec![Arg::Scoped(body)], js);
    code.outputs = vec!["items".to_owned()];
    code.others.push(("answer", "array"));
    Ok(Made {
        outputs: code.outputs.clone(),
        shape: Shape::Step(Box::new(code)),
        ..Made::default()
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::collections::BTreeSet;

    use serde_json::{Value, json};

    use super::{asked, plain, question};

    #[test]
    fn a_question_is_asked_and_read_back_by_its_own_words() {
        let mut taken = BTreeSet::new();
        let mut ask = |f: Value| question(0, &f, 2.3, &mut taken).unwrap();
        let first = ask(json!({ "fieldLabel": "Your name?", "requiredField": true }));
        assert_eq!(
            (first.name.as_str(), first.label.as_str()),
            ("your_name", "Your name?")
        );
        assert!(first.required);
        // Two with the same words are two answers.
        assert_eq!(
            ask(json!({ "fieldLabel": "Your name" })).name,
            "your_name_2"
        );
        let given = json!({ "fieldType": "hiddenField", "fieldName": "from", "fieldValue": "web" });
        let hidden = ask(given);
        assert_eq!(
            (hidden.kind, hidden.words, hidden.given),
            ("given", None, Some(json!("web")))
        );
    }

    #[test]
    fn each_kind_of_field_has_a_schema_the_page_can_ask_for() {
        let of = |kind: &str, more: Value| {
            let mut f = more;
            f["fieldOptions"] = json!({ "values": [{ "option": "A" }, { "option": "B" }] });
            asked(&f, kind, 2.3)
        };
        assert_eq!(of("dropdown", json!({})).1["enum"], json!(["A", "B"]));
        let (kind, ticks) = of("checkbox", json!({ "requiredField": true }));
        assert_eq!((kind, &ticks["minItems"]), ("list", &json!(1)));
        let types = "properties/contentType/enum";
        let one = |accept: &str| {
            let f = json!({ "multipleFiles": false, "acceptFileTypes": accept });
            of("file", f).1.pointer(&format!("/{types}")).cloned()
        };
        assert_eq!(
            one(".pdf, .png"),
            Some(json!(["application/pdf", "image/png"]))
        );
        // A type nobody knows here does not refuse the others.
        assert_eq!(one(".pdf, .xyz"), None);
        assert_eq!(of("file", json!({})).0, "files");
    }

    #[test]
    fn a_text_of_the_page_loses_its_tags() {
        assert_eq!(plain("=<p>Say <b>it</b></p>\n  <img src=x>"), "Say it");
    }
}
