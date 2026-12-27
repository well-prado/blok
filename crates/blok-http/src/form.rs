//! `form` on an http trigger (ADR 0080): the page on GET that asks for the route's `body`, and
//! the page a browser gets for what it sends. The request then goes through the route's own
//! checks, so its limits, its sign-in and its schema hold for the page as for any other client.

use std::collections::BTreeMap;
use std::time::Duration;

use blok_domain::http_form::{
    Ask, AskedForm, FORM_KEY, FormDone, FormDonePage, HttpForm, Question,
};
use blok_domain::response::is_local_path;
use blok_domain::schema::SchemaType;
use blok_domain::{BlokError, HttpTrigger, JsonSchema, MAX_BODY_BYTES};
use blok_engine::Engine;
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{Map, Value, json};

use crate::form_page::{Page, Texts, message_page};
use crate::handler::{HeaderValue, HttpAnswer, HttpRequest};
use crate::idempotency::{IDEMPOTENCY_HEADER, IdempotencyPolicy};
use crate::signature::header_first;

/// Where a captcha's answer waits between the form and the run. No client can send a header of
/// this name: `:` is not a character of one.
pub(crate) const CAPTCHA_SLOT: &str = ":captcha";
/// How long a filled form is remembered, unless the route has an `idempotency` of its own.
const REMEMBERED_MS: u64 = 24 * 60 * 60 * 1_000;

/// How often and how many times a form sent twice looks for the answer of the first: 20 s.
pub(crate) const LOOK_EVERY: Duration = Duration::from_millis(250);
pub(crate) const LOOKS: u32 = 80;

/// A route's form with its questions, worked out once.
#[derive(Debug, Clone)]
pub struct FormBinding {
    pub(crate) form: HttpForm,
    pub(crate) questions: Vec<Question>,
    /// The longest body the route takes.
    max_body: u64,
}

impl FormBinding {
    /// The form of a trigger; what is wrong with one `blokctl check` would refuse.
    pub(crate) fn of(http: &HttpTrigger) -> Result<Option<Self>, String> {
        let Some(form) = &http.form else {
            return Ok(None);
        };
        let empty = JsonSchema::any();
        let questions = match form.from {
            // Its node says them each time.
            Some(_) => Ok(Vec::new()),
            None => form.questions(http.body.as_ref().unwrap_or(&empty)),
        };
        Ok(Some(Self {
            form: (**form).clone(),
            questions: questions.map_err(|problems| problems.join(" "))?,
            max_body: http.max_body_bytes.unwrap_or(MAX_BODY_BYTES),
        }))
    }

    /// What the page asks now, by the node of `form.from`; `None` for a form that is always the
    /// same. Not a form, or one that cannot be asked, is what the page says instead.
    pub(crate) async fn ask_now(
        &self,
        engine: &Engine,
        request: &HttpRequest,
    ) -> Option<Result<(Self, JsonSchema), Instead>> {
        let node = self.form.from.as_ref()?;
        let input = json!({ "params": request.params, "query": request.query });
        let output = match engine.call_guard(node, input).await {
            Ok(output) => output,
            Err(err) => return Some(Err(Instead::Failed(err))),
        };
        Some(self.now(output).map_err(|why| {
            let log = engine.logger();
            why.unwrap_or_else(|why| {
                log.error(&format!("form.from {node} gave no form: {why}"));
                Instead::Broken
            })
        }))
    }

    /// The form in a node's answer; the error is what to show, or what is wrong with the answer.
    fn now(&self, output: Value) -> Result<(Self, JsonSchema), Result<Instead, String>> {
        let said: AskedForm = serde_json::from_value(output).map_err(|e| Err(e.to_string()))?;
        if let Some(to) = said.go_to {
            return Err(if is_local_path(&to) {
                Ok(Instead::GoTo(to))
            } else {
                Err(format!("goTo is \"{to}\", which is not a path of the app"))
            });
        }
        if let Some(page) = said.said {
            return Err(Ok(Instead::Said(page)));
        }
        if said.wait {
            return Err(Ok(Instead::Wait));
        }
        let Some(body) = said.body else {
            return Err(Err("it has no body, wait, goTo or said".to_owned()));
        };
        let form = self.form.with(said.form.unwrap_or_default());
        let form = form.map_err(Err)?;
        let questions = form.questions(&body);
        let questions = questions.map_err(|problems| Err(problems.join(" ")))?;
        let max_body = self.max_body;
        Ok((
            Self {
                form,
                questions,
                max_body,
            },
            body,
        ))
    }

    /// The page for a moment with nothing to fill.
    pub(crate) fn instead(&self, what: Instead, request: &HttpRequest) -> HttpAnswer {
        let texts = Texts::of(&self.form);
        let page = |status, title: &str, text: &str| {
            let ans = HttpAnswer::json(status, Value::Null);
            message_page(&self.form, ans, title, text)
        };
        match what {
            Instead::Wait => waiting(request, texts, page),
            Instead::GoTo(to) => {
                let mut ans = HttpAnswer::json(303, Value::Null);
                ans.headers.push(("location".to_owned(), to));
                ans.raw_body = Some(Vec::new());
                ans
            }
            Instead::Said(said) => page(
                200,
                said.title.as_deref().unwrap_or(texts.done_title),
                said.text.as_deref().unwrap_or(texts.done_text),
            ),
            Instead::Failed(err) => page(404, texts.problem, &err.message),
            Instead::Broken => page(
                500,
                texts.problem,
                texts.refusal(500, &Value::Null).as_str(),
            ),
        }
    }

    /// The most a file of `question` may weigh: what its schema says, and what the body takes.
    pub(crate) fn largest(&self, question: &Question) -> u64 {
        let file = question.schema.items.as_deref();
        let parts = file.unwrap_or(&question.schema).properties.as_ref();
        let said = parts.and_then(|p| p.get("size")?.maximum);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        said.map_or(self.max_body, |most| self.max_body.min(most as u64))
    }

    pub(crate) const fn captcha(&self) -> bool {
        self.form.captcha.is_some()
    }
}

/// What a page shows when its node has no form for it.
#[derive(Debug)]
pub(crate) enum Instead {
    Wait,
    GoTo(String),
    Said(FormDonePage),
    /// An error the node says to the person.
    Failed(BlokError),
    /// An answer nobody can draw: the log says why.
    Broken,
}

/// How many times a waiting page looks again by itself, some ten minutes in all; the query's own
/// name for the count.
const WAITS: u32 = 150;
const WAIT_KEY: &str = "_look";

/// The page that opens again in a moment, more slowly the longer it waits, and not without end.
fn waiting(
    request: &HttpRequest,
    texts: &Texts,
    page: impl Fn(u16, &str, &str) -> HttpAnswer,
) -> HttpAnswer {
    let query = request.query.as_object();
    let own = |(name, _): &(&String, &Value)| *name != WAIT_KEY;
    let looks = query.and_then(|q| q.get(WAIT_KEY)?.as_str()?.parse().ok());
    let looks = looks.unwrap_or(0_u32);
    if looks >= WAITS {
        return page(200, texts.working, texts.reload);
    }
    let mut ans = page(200, texts.working, texts.soon);
    let after = 1 + looks / 20;
    let kept = query.into_iter().flatten().filter(own);
    let kept = kept.filter_map(|(name, value)| {
        let value = value.as_str()?;
        Some(format!("&{}={}", in_a_path(name), in_a_path(value)))
    });
    let kept: String = kept.collect();
    let refresh = format!("{after}; url=?{WAIT_KEY}={}{kept}", looks + 1);
    ans.headers.push(("refresh".to_owned(), refresh));
    ans
}

/// What a route with a form and no `idempotency` keeps: a form sent twice counts once.
pub(crate) const fn remembered() -> IdempotencyPolicy {
    IdempotencyPolicy {
        required: false,
        ttl_ms: REMEMBERED_MS,
        cookie: None,
        retry_on: Vec::new(),
    }
}

/// Whether a browser sent its form and shows what comes back: not a script, nor an Inertia visit.
pub(crate) fn by_browser(headers: &BTreeMap<String, HeaderValue>) -> bool {
    let has = |name: &str, what: &str| {
        header_first(headers, name).is_some_and(|text| text.to_ascii_lowercase().contains(what))
    };
    let form = has("content-type", "application/x-www-form-urlencoded")
        || has("content-type", "multipart/form-data");
    form && has("accept", "text/html")
        && header_first(headers, "x-inertia").is_none()
        && header_first(headers, "precognition").is_none()
}

/// Whether the request opens the page, rather than sends it.
pub(crate) fn asks_page(request: &HttpRequest) -> bool {
    matches!(request.method.as_str(), "GET" | "HEAD")
}

/// A key for one filling of the form.
pub(crate) fn new_key() -> String {
    let mut bytes = [0u8; 16];
    // Without randomness the form goes out with no key, and is only not remembered.
    if SystemRandom::new().fill(&mut bytes).is_err() {
        return String::new();
    }
    format!("{:032x}", u128::from_be_bytes(bytes))
}

/// The request a browser's form makes: each input as the schema means it, the form's own key as
/// its `Idempotency-Key`, the captcha's answer aside.
pub(crate) fn as_request(form: &FormBinding, request: &HttpRequest) -> HttpRequest {
    let mut request = request.clone();
    let Value::Object(mut sent) = request.body.take() else {
        request.body = Value::Object(Map::new());
        return request;
    };
    if let Some(Value::String(key)) = sent.remove(FORM_KEY)
        && key.len() == 32
        && key.bytes().all(|b| b.is_ascii_hexdigit())
    {
        request
            .headers
            .entry(IDEMPOTENCY_HEADER.to_owned())
            .or_insert(HeaderValue::Single(key));
    }
    if let Some(captcha) = &form.form.captcha {
        let answer = sent.remove(captcha.provider.input());
        // hCaptcha answers under reCAPTCHA's name as well.
        sent.remove("g-recaptcha-response");
        let answer = answer.and_then(|a| a.as_str().map(str::to_owned));
        let answer = HeaderValue::Single(answer.unwrap_or_default());
        request.headers.insert(CAPTCHA_SLOT.to_owned(), answer);
    }
    for question in &form.questions {
        tidy(question, &mut sent);
    }
    request.body = Value::Object(sent);
    request
}

/// An input left empty is a value not given, and a box not ticked says no: a browser sends `""`
/// for the first and nothing for the second.
fn tidy(question: &Question, sent: &mut Map<String, Value>) {
    let name = &question.name;
    let kinds = question.schema.schema_type.as_ref().map(SchemaType::kinds);
    let nullable = kinds.is_some_and(|k| k.contains(&"null"));
    let no_file = |v: &Value| v["filename"] == "" && v["size"] == 0;
    match &question.ask {
        Ask::Tick => {
            // Ticked, or not there: what the box's value says is the page's, not the person's.
            let ticked = sent.get(name).is_some_and(|v| v != "false" && v != "");
            sent.insert(name.clone(), Value::Bool(ticked));
        }
        Ask::Some(_) => {
            sent.entry(name.clone())
                .or_insert_with(|| Value::Array(Vec::new()));
        }
        Ask::File { many, .. } => {
            match sent.get_mut(name) {
                Some(Value::Array(files)) => files.retain(|file| !no_file(file)),
                Some(file) if no_file(file) => drop(sent.remove(name)),
                _ => {}
            }
            if *many {
                sent.entry(name.clone())
                    .or_insert_with(|| Value::Array(Vec::new()));
            }
        }
        Ask::Line(_) | Ask::Lines | Ask::Number { .. } | Ask::One(_) => {
            if let Some(Value::String(text)) = sent.get_mut(name) {
                // A browser breaks the lines of a text as \r\n, which the person did not write.
                *text = text.replace("\r\n", "\n");
                if text.is_empty() && nullable {
                    sent.insert(name.clone(), Value::Null);
                } else if text.is_empty() {
                    sent.remove(name);
                }
            }
        }
    }
}

/// The empty form.
pub(crate) fn blank(form: &FormBinding) -> HttpAnswer {
    let page = Page {
        form,
        values: &Map::new(),
        errors: &[],
        problem: None,
    };
    page.answer(HttpAnswer::json(200, Value::Null))
}

/// A page that says why there is no form to fill (not signed in, over a limit).
pub(crate) fn no_form(form: &FormBinding, ans: HttpAnswer) -> HttpAnswer {
    let texts = Texts::of(&form.form);
    let said = texts.refusal(ans.status, &ans.body);
    message_page(&form.form, ans, texts.problem, &said)
}

/// What the browser that sent `request` shows for `ans`: the page after the form, or the form with
/// what the person wrote and what is wrong with it. An answer the workflow drew itself (a redirect,
/// a page, bytes) stays as it is.
pub(crate) fn shown(form: &FormBinding, request: &HttpRequest, ans: HttpAnswer) -> HttpAnswer {
    if ans.raw_body.is_some() || (300..400).contains(&ans.status) {
        return ans;
    }
    let texts = Texts::of(&form.form);
    if ans.status < 300 {
        return done(form, ans, texts);
    }
    if ans.body["error"] == "idempotency_key_in_use" {
        // The page's reload sends the same form with the same key, and gets the answer.
        return message_page(&form.form, ans, texts.working, texts.reload);
    }
    let empty = Map::new();
    let values = request.body.as_object().unwrap_or(&empty);
    let (mut errors, mut other) = (Vec::new(), None);
    let from_schema = ans.body["error"] == "invalid_request";
    for (path, said) in ans.body["fields"].as_object().unwrap_or(&empty) {
        let field = path.split(['.', '[']).next().unwrap_or(path);
        let said = said.as_str().unwrap_or_default();
        let Some(question) = form.questions.iter().find(|q| q.name == field) else {
            other = Some(said.to_owned());
            continue;
        };
        let said = if from_schema {
            texts.wrong(question, values.get(field), said)
        } else {
            said.to_owned()
        };
        if !errors.iter().any(|(q, _): &(&Question, _)| q.name == field) {
            errors.push((question, said));
        }
    }
    errors.sort_by_key(|(q, _)| form.questions.iter().position(|o| o.name == q.name));
    let problem = match (errors.is_empty(), other) {
        (false, other) => other,
        (true, Some(other)) => Some(other),
        (true, None) => Some(texts.refusal(ans.status, &ans.body)),
    };
    let page = Page {
        form,
        values,
        errors: &errors,
        problem: problem.as_deref(),
    };
    page.answer(ans)
}

fn done(form: &FormBinding, mut ans: HttpAnswer, texts: &Texts) -> HttpAnswer {
    let page = match &form.form.done {
        None => FormDonePage::default(),
        Some(FormDone::Text(text)) => FormDonePage {
            text: Some(text.clone()),
            ..FormDonePage::default()
        },
        Some(FormDone::Page(page)) => page.clone(),
    };
    if let Some(to) = &page.go_to {
        let to = filled(to, &ans.body, in_a_path);
        ans.status = 303;
        ans.headers.push(("location".to_owned(), to));
        ans.raw_body = Some(Vec::new());
        return ans;
    }
    let plain = |text: &str| text.to_owned();
    let read = |text: Option<&String>, own: &str| {
        // A run that goes on has no such field yet: the page keeps its own words.
        let text = text.map(|text| filled(text, &ans.body, plain));
        text.filter(|text| !text.trim().is_empty())
            .unwrap_or_else(|| own.to_owned())
    };
    let (title, text) = (
        read(page.title.as_ref(), texts.done_title),
        read(page.text.as_ref(), texts.done_text),
    );
    ans.status = 200;
    message_page(&form.form, ans, &title, &text)
}

/// `text` with each `{{name}}` as the answer's field of that name, nothing where it has none.
fn filled(text: &str, answer: &Value, write: impl Fn(&str) -> String) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once("{{") {
        out.push_str(before);
        let Some((name, after)) = after.split_once("}}") else {
            out.push_str("{{");
            rest = after;
            continue;
        };
        match &answer[name.trim()] {
            Value::String(text) => out.push_str(&write(text)),
            value @ (Value::Number(_) | Value::Bool(_)) => out.push_str(&write(&value.to_string())),
            _ => {}
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

/// `text` as one part of a path or query.
fn in_a_path(text: &str) -> String {
    text.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{filled, in_a_path, new_key};

    #[test]
    fn an_answer_goes_into_a_text_and_cannot_leave_its_place_in_a_path() {
        let answer = json!({ "id": 7, "name": "Ana", "x": "a/../b?c", "deep": {} });
        let say = |text| filled(text, &answer, str::to_owned);
        assert_eq!(say("{{name}}: {{ id }}{{deep}}{{none}} {{"), "Ana: 7 {{");
        assert_eq!(filled("/n/{{x}}", &answer, in_a_path), "/n/a%2F..%2Fb%3Fc");
        assert_eq!(new_key().len(), 32);
        assert_ne!(new_key(), new_key());
    }
}
