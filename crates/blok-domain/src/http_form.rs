//! `trigger.http.form`: a page that asks for the route's `body`, made from its schema, for a flow
//! that needs a form and no page of its own (ADR 0080). The page works without JavaScript; a host
//! draws it, this says what it asks for and when a schema cannot be asked for.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::contract::AuthPolicy;
use crate::ir::{HttpMethod, HttpTrigger, Workflow};
use crate::response::is_local_path;
use crate::schema::{JsonSchema, SchemaType};

/// The input that names one filling of the form, so sending it twice counts once.
pub const FORM_KEY: &str = "_form";
/// A text longer than this gets a box of several lines.
const LONG_TEXT: usize = 200;

/// `"form": { "title": "Contact", "submit": "Send", "done": "Thank you." }`, beside `body`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HttpForm {
    pub title: String,
    /// The node that says what to ask each time the page opens or is sent, in place of the
    /// trigger's `body`: a form whose questions a run or a table decides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// A paragraph under the title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intro: Option<String>,
    /// The button's text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done: Option<FormDone>,
    /// The fields to ask for, in order; every property of `body` when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<FormField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captcha: Option<FormCaptcha>,
    /// The language of the page's own texts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<FormLang>,
    /// The app's color, `#rrggbb`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// A picture above the title: a path of the app or an `https://` address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logo: Option<String>,
}

/// What the node of `form.from` answers: a form and the schema of what it sends, or why there is
/// none now.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AskedForm {
    /// The keys of a `form` that this page has for itself, over the trigger's own.
    #[serde(default)]
    pub form: Option<serde_json::Map<String, Value>>,
    /// The schema of what is sent.
    #[serde(default)]
    pub body: Option<JsonSchema>,
    /// The next form is not known yet: the page says so and looks again by itself for a while.
    #[serde(default)]
    pub wait: bool,
    /// Goes to this path of the app instead.
    #[serde(default)]
    pub go_to: Option<String>,
    /// Nothing is asked: the page says this.
    #[serde(default)]
    pub said: Option<FormDonePage>,
}

impl HttpForm {
    /// This form with the keys `own` gives it, or what is wrong with them.
    pub fn with(&self, own: serde_json::Map<String, Value>) -> Result<Self, String> {
        let mut whole = serde_json::to_value(self).map_err(|e| e.to_string())?;
        if let Value::Object(whole) = &mut whole {
            whole.remove("from");
            whole.extend(own.into_iter().filter(|(_, value)| !value.is_null()));
        }
        let form: Self = serde_json::from_value(whole).map_err(|e| e.to_string())?;
        match form.look_problems().into_iter().next() {
            Some(why) => Err(why),
            None => Ok(form),
        }
    }
}

/// What a form looks like; blok.json `defaults.form` says it for all of them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FormLook {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<FormLang>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logo: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum FormLang {
    #[default]
    #[serde(rename = "en")]
    En,
    #[serde(rename = "pt-BR")]
    PtBr,
}

/// What the person sees once the workflow answered. `{{name}}` reads the answer's field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum FormDone {
    Text(String),
    Page(FormDonePage),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FormDonePage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Goes to this path of the app instead, such as the form of the next step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go_to: Option<String>,
}

/// A field by its name alone, or with the words around it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum FormField {
    Name(String),
    Words(FormWords),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FormWords {
    pub name: String,
    /// The question (the name in words when absent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// A line under the question (the schema's `description` when absent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help: Option<String>,
    /// What a person reads for each value of an `enum`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub options: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FormCaptcha {
    pub provider: CaptchaProvider,
    /// The public key of the widget; the secret one is in the connection `captcha/verify@1` binds.
    pub site_key: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CaptchaProvider {
    Turnstile,
    Hcaptcha,
}

impl CaptchaProvider {
    /// The input its widget adds to the form.
    #[must_use]
    pub const fn input(self) -> &'static str {
        match self {
            Self::Turnstile => "cf-turnstile-response",
            Self::Hcaptcha => "h-captcha-response",
        }
    }
}

/// How a field is asked.
#[derive(Debug, Clone, PartialEq)]
pub enum Ask {
    /// One line, with the `type` of its input.
    Line(&'static str),
    Lines,
    Number {
        whole: bool,
    },
    /// A box to tick.
    Tick,
    /// One of a few values, each with its words.
    One(Vec<(String, String)>),
    /// Any of a few values.
    Some(Vec<(String, String)>),
    /// A file, with the types it may have.
    File {
        types: Vec<String>,
        many: bool,
    },
}

/// One question of a form.
#[derive(Debug, Clone, PartialEq)]
pub struct Question {
    pub name: String,
    pub label: String,
    pub help: Option<String>,
    pub required: bool,
    pub ask: Ask,
    pub schema: JsonSchema,
}

fn is_kind(schema: &JsonSchema, kind: &str) -> bool {
    let kinds = schema.schema_type.as_ref().map(SchemaType::kinds);
    kinds.is_some_and(|kinds| {
        kinds.contains(&kind) && kinds.iter().all(|k| *k == kind || *k == "null")
    })
}

/// A file as the host hands it over: `{ filename, contentType, size, base64 }`.
fn file_types(schema: &JsonSchema) -> Option<Vec<String>> {
    let parts = schema.properties.as_ref()?;
    parts.get("base64").filter(|_| is_kind(schema, "object"))?;
    let types = parts
        .get("contentType")
        .and_then(|t| t.enum_values.as_ref());
    let texts = types.into_iter().flatten().filter_map(Value::as_str);
    Some(texts.map(str::to_owned).collect())
}

fn choices(schema: &JsonSchema, words: &FormWords) -> Option<Vec<(String, String)>> {
    let values = schema.enum_values.as_ref()?;
    let texts = values.iter().filter(|v| !v.is_null()).map(|value| {
        let text = value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_owned);
        let said = words.options.get(&text).cloned();
        (text.clone(), said.unwrap_or(text))
    });
    Some(texts.collect())
}

/// How to ask for a value of `schema`, or `None` when a form cannot.
fn ask(schema: &JsonSchema, words: &FormWords) -> Option<Ask> {
    if schema.any_of.is_some() || schema.one_of.is_some() || schema.all_of.is_some() {
        return None;
    }
    if is_kind(schema, "array") {
        let item = schema.items.as_deref()?;
        return match file_types(item) {
            Some(types) => Some(Ask::File { types, many: true }),
            None => choices(item, words).map(Ask::Some),
        };
    }
    if let Some(types) = file_types(schema) {
        return Some(Ask::File { types, many: false });
    }
    if is_kind(schema, "boolean") {
        return Some(Ask::Tick);
    }
    if let Some(choices) = choices(schema, words) {
        return Some(Ask::One(choices));
    }
    if is_kind(schema, "integer") || is_kind(schema, "number") {
        let whole = is_kind(schema, "integer");
        return Some(Ask::Number { whole });
    }
    if !is_kind(schema, "string") {
        return None;
    }
    match schema.format.as_deref() {
        None if schema.max_length.is_some_and(|max| max > LONG_TEXT) => Some(Ask::Lines),
        None | Some("uuid" | "ipv4" | "ipv6" | "hostname") => Some(Ask::Line("text")),
        Some("email") => Some(Ask::Line("email")),
        Some("uri") => Some(Ask::Line("url")),
        Some("date") => Some(Ask::Line("date")),
        Some("password") => Some(Ask::Line("password")),
        Some(_) => None,
    }
}

/// `firstName` and `first_name` as a person writes them: `First name`.
fn in_words(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c == '_' || c == '-' {
            out.push(' ');
        } else if c.is_uppercase() && !out.is_empty() {
            out.push(' ');
            out.extend(c.to_lowercase());
        } else if out.is_empty() {
            out.extend(c.to_uppercase());
        } else {
            out.push(c);
        }
    }
    out
}

impl HttpForm {
    /// What the form asks, in order; a problem for each property it cannot ask for.
    pub fn questions(&self, body: &JsonSchema) -> Result<Vec<Question>, Vec<String>> {
        let empty = BTreeMap::new();
        let properties = body.properties.as_ref().unwrap_or(&empty);
        let required = body.required.clone().unwrap_or_default();
        let (mut out, mut problems) = (Vec::new(), Vec::new());
        for words in self.asked(properties, &required) {
            let name = words.name.as_str();
            let Some(schema) = properties.get(name) else {
                problems.push(format!(
                    "The trigger's form asks for \"{name}\", which its body does not have."
                ));
                continue;
            };
            let Some(ask) = ask(schema, &words) else {
                problems.push(format!(
                    "The trigger's form cannot ask for \"{name}\": it asks for texts (format email, uri, date, password), numbers, booleans, an enum, a list of an enum and files ({{ filename, contentType, size, base64 }}). Name the fields to ask for in form.fields, or write a page."
                ));
                continue;
            };
            out.push(Question {
                label: words.label.clone().unwrap_or_else(|| in_words(name)),
                help: words.help.clone().or_else(|| schema.description.clone()),
                required: required.contains(&words.name),
                ask,
                schema: schema.clone(),
                name: words.name,
            });
        }
        for name in required {
            let filled = properties.get(&name).is_some_and(|p| p.default.is_some());
            let known = out.iter().any(|q| q.name == name)
                || problems.iter().any(|p| p.contains(&format!("\"{name}\"")));
            if !filled && !known {
                problems.push(format!(
                    "The trigger's form does not ask for \"{name}\", which its body requires. Add it to form.fields."
                ));
            }
        }
        if out.is_empty() && problems.is_empty() {
            problems.push("The trigger's form has nothing to ask: give the trigger a body with the fields' schema.".to_owned());
        }
        if problems.is_empty() {
            Ok(out)
        } else {
            Err(problems)
        }
    }

    /// The fields named, or every property: the required ones as `required` orders them first.
    fn asked(
        &self,
        properties: &BTreeMap<String, JsonSchema>,
        required: &[String],
    ) -> Vec<FormWords> {
        let named = |name: &String| FormWords {
            name: name.clone(),
            ..FormWords::default()
        };
        if self.fields.is_empty() {
            let first = required
                .iter()
                .filter(|name| properties.contains_key(*name));
            let rest = properties.keys().filter(|name| !required.contains(name));
            return first.chain(rest).map(named).collect();
        }
        let words = self.fields.iter().map(|field| match field {
            FormField::Name(name) => named(name),
            FormField::Words(words) => words.clone(),
        });
        words.collect()
    }
}

/// Whether `text` is `#rrggbb`, the only form of a color that goes into a page's style.
#[must_use]
pub fn is_color(text: &str) -> bool {
    let hex = text.strip_prefix('#').unwrap_or_default();
    hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

impl HttpForm {
    /// Takes from `base` the look this form does not say.
    pub fn wear(&mut self, base: &FormLook) {
        self.lang = self.lang.or(base.lang);
        self.color = self.color.take().or_else(|| base.color.clone());
        self.logo = self.logo.take().or_else(|| base.logo.clone());
    }

    fn look_problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(color) = self.color.as_deref().filter(|c| !is_color(c)) {
            out.push(format!(
                "The form's color is \"{color}\". Write it as \"#0a7d4f\"."
            ));
        }
        let shows = |logo: &str| is_local_path(logo) || logo.starts_with("https://");
        if let Some(logo) = self.logo.as_deref().filter(|l| !shows(l)) {
            out.push(format!(
                "The form's logo is \"{logo}\". It is a path of the app (\"/logo.svg\") or an https:// address."
            ));
        }
        out
    }
}

/// What is wrong with a trigger's `form`.
pub(crate) fn problems(workflow: &Workflow, http: &HttpTrigger) -> Vec<String> {
    let Some(form) = &http.form else {
        return Vec::new();
    };
    let mut out = form.look_problems();
    if form.title.trim().is_empty() {
        out.push("The trigger's form has no title.".to_owned());
    }
    if let Some((method, path)) = http.routes().find(|(m, _)| *m != HttpMethod::Post) {
        out.push(format!(
            "The trigger has a form, which a browser sends with POST, and {} {path} is not one.",
            method.as_str()
        ));
    }
    let own_keys = |auth: &AuthPolicy| auth.verify.is_some();
    let apart = [
        ("lines", http.lines.is_some()),
        ("frames", http.frames.is_some()),
        ("live", http.live.is_some()),
        ("stream", http.stream.is_some()),
        ("signature", http.signature.is_some()),
        ("accept", http.accept.is_some()),
        ("auth.verify", http.auth.as_ref().is_some_and(own_keys)),
    ];
    for (key, _) in apart.iter().filter(|(_, set)| *set) {
        out.push(format!(
            "The trigger has a form and {key}, which no browser's form can go with. Take one out."
        ));
    }
    let empty = JsonSchema::any();
    let body = http.body.as_ref().unwrap_or(&empty);
    if form.from.is_none() {
        out.extend(form.questions(body).err().unwrap_or_default());
    } else if http.body.is_some() || !form.fields.is_empty() {
        out.push("The trigger's form has from, whose node gives the fields and their schema, and a body or fields of its own. Take one out.".to_owned());
    }
    if let Some(FormDone::Page(done)) = &form.done
        && let Some(to) = done.go_to.as_deref().filter(|to| !is_local_path(to))
    {
        out.push(format!(
            "The form's done.goTo is \"{to}\". It is a path of the app, like \"/apply/{{{{runId}}}}/documents\"."
        ));
    }
    let reads = serde_json::to_string(&workflow.steps).is_ok_and(|t| t.contains("request.captcha"));
    if form.captcha.is_some() && !reads {
        out.push(
            "The trigger's form has a captcha that no step checks, so it stops nobody. Make the first step a captcha/verify@1 with \"token\": \"${request.captcha}\"."
                .to_owned(),
        );
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use serde_json::{Value, json};

    use super::{Ask, HttpForm, in_words};
    use crate::checker::check_workflows;

    fn trigger(form: &Value, body: &Value) -> Value {
        json!({ "method": "POST", "path": "/contact", "auth": { "mode": "public" }, "body": body, "form": form })
    }

    fn found(http: &Value) -> String {
        let wf = json!({ "name": "contact", "trigger": { "http": http }, "result": "ok",
            "steps": [{ "name": "n", "node": "test/n@1" }] });
        let set = [(
            "workflows/contact@1".to_owned(),
            serde_json::from_value(wf).unwrap(),
        )];
        let contract = json!({ "id": "test/n@1", "input": { "type": "object" }, "output": { "type": "object" } });
        let contracts = [(
            "test/n@1".to_owned(),
            serde_json::from_value(contract).unwrap(),
        )];
        check_workflows(&set, &contracts.into()).0.join(" | ")
    }

    fn body() -> Value {
        json!({ "type": "object", "required": ["name", "topic"], "properties": {
            "name": { "type": "string" },
            "topic": { "type": "string", "enum": ["a", "b"] },
            "about": { "type": "string", "maxLength": 2000 },
            "birth": { "type": ["string", "null"], "format": "date" },
            "cv": { "type": "object", "properties": { "base64": { "type": "string" }, "contentType": { "enum": ["application/pdf"] } } },
            "days": { "type": "array", "items": { "enum": [1, 2] } },
            "guests": { "type": "integer" },
            "terms": { "type": "boolean" }
        } })
    }

    #[test]
    fn a_schema_becomes_questions_with_the_required_ones_first() {
        let form: HttpForm = serde_json::from_value(json!({ "title": "T" })).unwrap();
        let body = serde_json::from_value(body()).unwrap();
        let asked = form.questions(&body).unwrap();
        let names: Vec<&str> = asked.iter().map(|q| q.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "name", "topic", "about", "birth", "cv", "days", "guests", "terms"
            ]
        );
        assert_eq!(asked[0].ask, Ask::Line("text"));
        assert_eq!(asked[2].ask, Ask::Lines);
        assert_eq!(asked[3].ask, Ask::Line("date"));
        assert!(matches!(&asked[4].ask, Ask::File { types, many: false } if types.len() == 1));
        assert!(matches!(&asked[5].ask, Ask::Some(c) if c.len() == 2));
        assert_eq!(asked[6].ask, Ask::Number { whole: true });
        assert_eq!(asked[7].ask, Ask::Tick);
        assert_eq!(in_words("firstName"), "First name");
        assert_eq!(in_words("order_id"), "Order id");
    }

    #[test]
    fn check_says_what_a_form_cannot_do() {
        let form = json!({ "title": "Contact" });
        assert_eq!(found(&trigger(&form, &body())), "");
        let with = |key: &str, value: Value| {
            let mut http = trigger(&form, &body());
            http[key] = value;
            found(&http)
        };
        assert!(with("method", json!("PUT")).contains("sends with POST"));
        assert!(with("accept", json!("application/json")).contains("form and accept"));
        let deep = json!({ "type": "object", "properties": { "address": { "type": "object" } } });
        assert!(with("body", deep).contains("cannot ask for \"address\""));
        assert!(with("body", json!({ "type": "object" })).contains("nothing to ask"));
        let form_with = |more: Value| {
            let mut form = form.clone();
            form.as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            found(&trigger(&form, &body()))
        };
        assert!(form_with(json!({ "fields": ["name"] })).contains("does not ask for \"topic\""));
        assert!(
            form_with(json!({ "fields": ["name", "topic", "x"] })).contains("body does not have")
        );
        assert!(form_with(json!({ "color": "red" })).contains("#0a7d4f"));
        assert!(form_with(json!({ "logo": "javascript:x" })).contains("https://"));
        assert!(form_with(json!({ "done": { "goTo": "//evil.example" } })).contains("goTo"));
        let captcha = json!({ "captcha": { "provider": "turnstile", "siteKey": "k" } });
        assert!(form_with(captcha).contains("no step checks"));
    }

    #[test]
    fn the_page_takes_the_routes_own_get() {
        let route = |name: &str, http: Value| {
            let wf = json!({ "name": name, "trigger": { "http": http }, "result": "ok",
                "steps": [{ "name": "n", "node": "test/n@1" }] });
            (
                format!("workflows/{name}@1"),
                serde_json::from_value(wf).unwrap(),
            )
        };
        let page = json!({ "method": "GET", "path": "/contact", "auth": { "mode": "public" } });
        let set = [
            route("a", trigger(&json!({ "title": "T" }), &body())),
            route("b", page),
        ];
        let said = check_workflows(&set, &[].into()).0.join(" | ");
        assert!(said.contains("both answer GET /contact"), "{said}");
    }
}
