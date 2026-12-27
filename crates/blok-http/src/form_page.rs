//! The HTML of a route's `form`: labels, help and errors tied to their inputs, no JavaScript, light
//! and dark, readable on a phone. Every text of the app or of the person is escaped.

use std::fmt::Write as _;

use blok_domain::http_form::{
    Ask, CaptchaProvider, FORM_KEY, FormCaptcha, FormLang, HttpForm, Question, is_color,
};
use serde_json::{Map, Value};

use crate::form::{FormBinding, new_key};
use crate::handler::HttpAnswer;

const STYLE: &str = include_str!("form.css");
/// Past this many values a list opens instead of showing them all.
const SHOWN_CHOICES: usize = 6;

/// The page's own words, in its language.
pub(crate) struct Texts {
    lang: &'static str,
    send: &'static str,
    optional: &'static str,
    choose: &'static str,
    again: &'static str,
    /// The most a file may weigh, in place of `{}`.
    weighs: &'static str,
    errors: &'static str,
    script: &'static str,
    pub(crate) problem: &'static str,
    pub(crate) done_title: &'static str,
    pub(crate) done_text: &'static str,
    pub(crate) working: &'static str,
    pub(crate) reload: &'static str,
    pub(crate) soon: &'static str,
    /// Missing: a text, a choice, a tick, a file.
    missing: [&'static str; 4],
    email: &'static str,
    uri: &'static str,
    date: &'static str,
    number: &'static str,
    whole: &'static str,
    choice: &'static str,
    file_type: &'static str,
    /// Each with the limit in place of `{}`.
    limits: [&'static str; 6],
    /// Of a status: 401, 403, 413, 429, reused, any other.
    refused: [&'static str; 6],
}

const EN: Texts = Texts {
    lang: "en",
    send: "Send",
    optional: "optional",
    choose: "Choose one",
    again: "Choose the file again.",
    weighs: "Up to {}.",
    errors: "Check what is marked below",
    script: "This form has a check against robots that needs JavaScript. Turn it on to send the form.",
    problem: "This did not work",
    done_title: "Received",
    done_text: "Thank you. Your answers were sent.",
    working: "Still working on it",
    reload: "Your answers arrived and are being processed. Reload this page in a moment to see the result: they count only once.",
    soon: "This page goes on by itself in a moment.",
    missing: [
        "Fill this in.",
        "Choose an option.",
        "Tick this box to go on.",
        "Choose a file.",
    ],
    email: "Write a whole e-mail address, like name@example.com.",
    uri: "Write a whole address, like https://example.com.",
    date: "Write a date that exists.",
    number: "Write a number.",
    whole: "Write a whole number.",
    choice: "Choose one of the options.",
    file_type: "This type of file is not accepted.",
    limits: [
        "It must be {} or more.",
        "It must be {} or less.",
        "Write at least {} characters.",
        "Write at most {} characters.",
        "Choose at least {}.",
        "Choose at most {}.",
    ],
    refused: [
        "You need to sign in to use this form.",
        "Your account may not use this form.",
        "What you sent is too large. Choose a smaller file.",
        "Too many tries in a short time. Wait a little and send again.",
        "This form was sent before with other answers. To send these too, send once more.",
        "Something went wrong on our side, and we could not confirm that your answers were taken. Try again in a moment.",
    ],
};

const PT: Texts = Texts {
    lang: "pt-BR",
    send: "Enviar",
    optional: "opcional",
    choose: "Escolha uma opção",
    again: "Escolha o arquivo de novo.",
    weighs: "Até {}.",
    errors: "Confira o que está marcado abaixo",
    script: "Este formulário tem uma verificação contra robôs que precisa de JavaScript. Ative o JavaScript para enviar.",
    problem: "Não deu certo",
    done_title: "Recebido",
    done_text: "Obrigado. Suas respostas foram enviadas.",
    working: "Ainda estamos processando",
    reload: "Suas respostas chegaram e estão sendo processadas. Recarregue esta página daqui a pouco para ver o resultado: elas contam uma vez só.",
    soon: "Esta página continua sozinha daqui a pouco.",
    missing: [
        "Preencha este campo.",
        "Escolha uma opção.",
        "Marque esta opção para continuar.",
        "Escolha um arquivo.",
    ],
    email: "Escreva um e-mail completo, como nome@exemplo.com.",
    uri: "Escreva um endereço completo, como https://exemplo.com.",
    date: "Escreva uma data que existe.",
    number: "Escreva um número.",
    whole: "Escreva um número inteiro.",
    choice: "Escolha uma das opções.",
    file_type: "Este tipo de arquivo não é aceito.",
    limits: [
        "Precisa ser {} ou mais.",
        "Precisa ser {} ou menos.",
        "Escreva pelo menos {} caracteres.",
        "Escreva no máximo {} caracteres.",
        "Escolha pelo menos {}.",
        "Escolha no máximo {}.",
    ],
    refused: [
        "Entre na sua conta para usar este formulário.",
        "Sua conta não pode usar este formulário.",
        "O que você enviou é grande demais. Escolha um arquivo menor.",
        "Muitas tentativas em pouco tempo. Espere um pouco e envie de novo.",
        "Este formulário já foi enviado com outras respostas. Para enviar estas também, envie mais uma vez.",
        "Algo deu errado do nosso lado e não deu para confirmar que suas respostas foram recebidas. Tente de novo daqui a pouco.",
    ],
};

impl Texts {
    pub(crate) const fn of(form: &HttpForm) -> &'static Self {
        match form.lang {
            Some(FormLang::PtBr) => &PT,
            _ => &EN,
        }
    }

    /// Why the host or the workflow refused: the workflow's own words when they are for people.
    pub(crate) fn refusal(&self, status: u16, body: &Value) -> String {
        let [sign_in, forbidden, large, often, reused, broken] = self.refused;
        let code = body["error"].as_str().unwrap_or_default();
        match (status, code) {
            (401, _) => sign_in,
            (403, "forbidden") => forbidden,
            (413, _) => large,
            (429, _) => often,
            (_, "idempotency_key_reused") => reused,
            (500.., _) => broken,
            _ => body["message"]
                .as_str()
                .filter(|m| !m.is_empty())
                .unwrap_or(broken),
        }
        .to_owned()
    }

    /// What is wrong with an answer, by its schema; the host's own words for the rest.
    pub(crate) fn wrong(&self, question: &Question, value: Option<&Value>, said: &str) -> String {
        let schema = &question.schema;
        let [text, choice, tick, file] = self.missing;
        let empty = value.is_none_or(|v| v.is_null() || v == &Value::Array(Vec::new()));
        let [least, most, short, long, few, many] = self.limits;
        let limit = |text: &str, n: String| text.replace("{}", &n);
        match &question.ask {
            Ask::Tick => return tick.to_owned(),
            Ask::File { .. } if empty => return file.to_owned(),
            Ask::File { .. } if said.contains("one of") => return self.file_type.to_owned(),
            Ask::File { .. } if said.contains("<=") => return self.refused[2].to_owned(),
            Ask::One(_) | Ask::Some(_) if empty => return choice.to_owned(),
            Ask::One(_) => return self.choice.to_owned(),
            _ if empty => return text.to_owned(),
            Ask::Line("email") => return self.email.to_owned(),
            Ask::Line("url") => return self.uri.to_owned(),
            Ask::Line("date") => return self.date.to_owned(),
            Ask::Number { whole } => {
                let typed = value.and_then(|v| written(v).trim().parse::<f64>().ok());
                let Some(number) = typed else {
                    let which = if *whole { self.whole } else { self.number };
                    return which.to_owned();
                };
                if let Some(min) = schema.minimum.filter(|min| number < *min) {
                    return limit(least, min.to_string());
                }
                if let Some(max) = schema.maximum.filter(|max| number > *max) {
                    return limit(most, max.to_string());
                }
                if *whole && number.fract() != 0.0 {
                    return self.whole.to_owned();
                }
            }
            Ask::Line(_) | Ask::Lines => {
                let length = value
                    .and_then(Value::as_str)
                    .map_or(0, |t| t.chars().count());
                if let Some(min) = schema.min_length.filter(|min| length < *min) {
                    return limit(short, min.to_string());
                }
                if let Some(max) = schema.max_length.filter(|max| length > *max) {
                    return limit(long, max.to_string());
                }
            }
            Ask::Some(_) | Ask::File { .. } => {
                let count = value.and_then(Value::as_array).map_or(0, Vec::len);
                if let Some(min) = schema.min_items.filter(|min| count < *min) {
                    return limit(few, min.to_string());
                }
                if let Some(max) = schema.max_items.filter(|max| count > *max) {
                    return limit(many, max.to_string());
                }
            }
        }
        said.to_owned()
    }
}

/// `bytes` as a person reads them, never more than they are.
fn size(bytes: u64) -> String {
    match bytes {
        1_048_576.. => format!("{} MB", bytes / 1_048_576),
        1_024.. => format!("{} KB", bytes / 1_024),
        _ => format!("{bytes} bytes"),
    }
}

/// `text` safe between tags and inside quotes.
fn esc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// The form, with what the person wrote and what is wrong with it.
pub(crate) struct Page<'a> {
    pub(crate) form: &'a FormBinding,
    pub(crate) values: &'a Map<String, Value>,
    pub(crate) errors: &'a [(&'a Question, String)],
    /// What is wrong with no field in particular.
    pub(crate) problem: Option<&'a str>,
}

impl Page<'_> {
    /// `ans` with this page as its body.
    pub(crate) fn answer(&self, ans: HttpAnswer) -> HttpAnswer {
        let form = &self.form.form;
        let texts = Texts::of(form);
        let files = |q: &Question| matches!(q.ask, Ask::File { .. });
        let enctype = if self.form.questions.iter().any(files) {
            " enctype=\"multipart/form-data\""
        } else {
            ""
        };
        let mut main = format!("<h1>{}</h1>", esc(&form.title));
        if let Some(intro) = &form.intro {
            let _ = write!(main, "<p class=\"intro\">{}</p>", esc(intro));
        }
        self.summary(texts, &mut main);
        let _ = write!(main, "<form method=\"post\"{enctype}>");
        let _ = write!(
            main,
            "<input type=\"hidden\" name=\"{FORM_KEY}\" value=\"{}\">",
            new_key()
        );
        for question in &self.form.questions {
            self.field(question, texts, &mut main);
        }
        if let Some(captcha) = &form.captcha {
            widget(captcha, texts, &mut main);
        }
        let send = form.submit.as_deref().unwrap_or(texts.send);
        let _ = write!(
            main,
            "<button type=\"submit\">{}</button></form>",
            esc(send)
        );
        // A browser says the title first when the page loads: with errors, that there are some.
        let title = if self.errors.is_empty() && self.problem.is_none() {
            form.title.clone()
        } else {
            format!("{}: {}", texts.problem, form.title)
        };
        whole(form, texts, &title, &main, ans)
    }

    /// The list of what is wrong, each with a link to its field; a screen reader hears it at once.
    fn summary(&self, texts: &Texts, out: &mut String) {
        if self.errors.is_empty() && self.problem.is_none() {
            return;
        }
        let title = if self.errors.is_empty() {
            texts.problem
        } else {
            texts.errors
        };
        let _ = write!(
            out,
            "<div class=\"wrong\" role=\"alert\" tabindex=\"-1\" autofocus><h2>{title}</h2>"
        );
        if let Some(problem) = self.problem {
            let _ = write!(out, "<p>{}</p>", esc(problem));
        }
        if !self.errors.is_empty() {
            out.push_str("<ul>");
            for (question, said) in self.errors {
                // A question already ends with its own mark.
                let mark = if question.label.ends_with(['?', '.', ':']) {
                    ""
                } else {
                    ":"
                };
                let _ = write!(
                    out,
                    "<li><a href=\"#f-{}\">{}{mark} {}</a></li>",
                    esc(&question.name),
                    esc(&question.label),
                    esc(said)
                );
            }
            out.push_str("</ul>");
        }
        out.push_str("</div>");
    }

    fn field(&self, question: &Question, texts: &Texts, out: &mut String) {
        let name = esc(&question.name);
        let error = self.errors.iter().find(|(q, _)| q.name == question.name);
        let mut about = Vec::new();
        let mut notes = String::new();
        let mut help = question.help.clone().unwrap_or_default();
        if matches!(question.ask, Ask::File { .. }) {
            // Without JavaScript nothing weighs a file before it is sent, so the page says it.
            let most = size(self.form.largest(question));
            help = format!("{help} {}", texts.weighs.replace("{}", &most));
        }
        let help = help.trim();
        if !help.is_empty() {
            let _ = write!(notes, "<p class=\"help\" id=\"h-{name}\">{}</p>", esc(help));
            about.push(format!("h-{name}"));
        }
        // A page never fills a file input: what was chosen is gone.
        let had_file = matches!(question.ask, Ask::File { .. })
            && self.values.get(&question.name).is_some_and(|v| {
                v.as_array()
                    .map_or_else(|| v.is_object(), |f| !f.is_empty())
            });
        let said = match error {
            Some((_, said)) => Some(said.as_str()),
            None if had_file => Some(texts.again),
            None => None,
        };
        if let Some(said) = said {
            let _ = write!(
                notes,
                "<p class=\"error\" id=\"e-{name}\">{}</p>",
                esc(said)
            );
            about.push(format!("e-{name}"));
        }
        let mut attrs = String::new();
        if !about.is_empty() {
            let _ = write!(attrs, " aria-describedby=\"{}\"", about.join(" "));
        }
        if error.is_some() {
            attrs.push_str(" aria-invalid=\"true\"");
        }
        let optional = if question.required || question.ask == Ask::Tick {
            String::new()
        } else {
            format!(" <span class=\"optional\">({})</span>", texts.optional)
        };
        let label = format!("{}{optional}", esc(&question.label));
        let class = if error.is_some() {
            "field bad"
        } else {
            "field"
        };
        let _ = write!(out, "<div class=\"{class}\">");
        self.input(question, &label, &notes, &attrs, texts, out);
        out.push_str("</div>");
    }

    fn input(
        &self,
        question: &Question,
        label: &str,
        notes: &str,
        attrs: &str,
        texts: &Texts,
        out: &mut String,
    ) {
        let name = esc(&question.name);
        let value = self
            .values
            .get(&question.name)
            .or(question.schema.default.as_ref());
        let text = value.filter(|v| !v.is_null()).map(written);
        let text = text.unwrap_or_default();
        let required = if question.required { " required" } else { "" };
        let head = format!("<label for=\"f-{name}\">{label}</label>{notes}");
        let base = format!("id=\"f-{name}\" name=\"{name}\"{attrs}{required}");
        let _ = match &question.ask {
            Ask::Line(kind) => {
                // A password is never written back into a page.
                let shown = if *kind == "password" { "" } else { &text };
                let (hints, shown) = (hints(question, kind), esc(shown));
                write!(
                    out,
                    "{head}<input type=\"{kind}\" {base}{hints} value=\"{shown}\">"
                )
            }
            Ask::Lines => {
                let (hints, shown) = (hints(question, "lines"), esc(&text));
                write!(
                    out,
                    "{head}<textarea rows=\"6\" {base}{hints}>\n{shown}</textarea>"
                )
            }
            Ask::Number { whole } => {
                let mode = if *whole { "numeric" } else { "decimal" };
                let (range, shown) = (range(question, *whole), esc(&text));
                write!(
                    out,
                    "{head}<input type=\"number\" inputmode=\"{mode}\" {base}{range} value=\"{shown}\">"
                )
            }
            Ask::Tick => tick(question, label, notes, attrs, text == "true", out),
            Ask::File { types, many } => {
                let accept = if types.is_empty() {
                    String::new()
                } else {
                    format!(" accept=\"{}\"", esc(&types.join(",")))
                };
                let many = if *many { " multiple" } else { "" };
                write!(out, "{head}<input type=\"file\" {base}{accept}{many}>")
            }
            Ask::One(choices) if choices.len() > SHOWN_CHOICES => {
                select(&head, &base, texts.choose, choices, &text, out)
            }
            Ask::One(choices) => {
                let given = [text];
                let kind = ("radio", required);
                group(&name, label, notes, attrs, kind, choices, &given, out)
            }
            Ask::Some(choices) => {
                let given: Vec<String> = match value {
                    Some(Value::Array(list)) => list.iter().map(written).collect(),
                    _ => vec![text],
                };
                let kind = ("checkbox", "");
                group(&name, label, notes, attrs, kind, choices, &given, out)
            }
        };
    }
}

/// A value as its input holds it.
fn written(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned)
}

fn tick(
    question: &Question,
    label: &str,
    notes: &str,
    attrs: &str,
    ticked: bool,
    out: &mut String,
) -> std::fmt::Result {
    let name = esc(&question.name);
    let ticked = if ticked { " checked" } else { "" };
    let must = question.schema.const_value == Some(Value::Bool(true));
    let must = if must { " required" } else { "" };
    write!(
        out,
        "<div class=\"tick\"><input type=\"checkbox\" id=\"f-{name}\" name=\"{name}\" value=\"true\"{attrs}{must}{ticked}><label for=\"f-{name}\">{label}</label></div>{notes}"
    )
}

fn select(
    head: &str,
    base: &str,
    choose: &str,
    choices: &[(String, String)],
    given: &str,
    out: &mut String,
) -> std::fmt::Result {
    write!(
        out,
        "{head}<select {base}><option value=\"\">{choose}</option>"
    )?;
    for (value, said) in choices {
        let on = if value == given { " selected" } else { "" };
        let (value, said) = (esc(value), esc(said));
        write!(out, "<option value=\"{value}\"{on}>{said}</option>")?;
    }
    out.write_str("</select>")
}

/// Choices shown together, under one question.
#[allow(clippy::too_many_arguments)] // the parts of one piece of HTML
fn group(
    name: &str,
    label: &str,
    notes: &str,
    attrs: &str,
    (kind, required): (&str, &str),
    choices: &[(String, String)],
    given: &[String],
    out: &mut String,
) -> std::fmt::Result {
    // Only a radio group has a state of its own to call invalid; a fieldset does not.
    let about = attrs.replace(" aria-invalid=\"true\"", "");
    write!(out, "<fieldset{about}><legend>{label}</legend>{notes}")?;
    for (at, (value, said)) in choices.iter().enumerate() {
        // The first one has the field's own id, where the list of errors links to.
        let id = if at == 0 {
            format!("f-{name}")
        } else {
            format!("f-{name}-{at}")
        };
        let checked = if given.contains(value) {
            " checked"
        } else {
            ""
        };
        write!(
            out,
            "<div class=\"tick\"><input type=\"{kind}\" id=\"{id}\" name=\"{name}\" value=\"{}\"{required}{checked}><label for=\"{id}\">{}</label></div>",
            esc(value),
            esc(said)
        )?;
    }
    out.write_str("</fieldset>")
}

/// What a text input may say of its field: its length, and what a browser fills in by itself.
fn hints(question: &Question, kind: &str) -> String {
    let mut out = String::new();
    let schema = &question.schema;
    if let Some(min) = schema.min_length.filter(|min| *min > 1) {
        let _ = write!(out, " minlength=\"{min}\"");
    }
    if let Some(max) = schema.max_length {
        let _ = write!(out, " maxlength=\"{max}\"");
    }
    let name = question.name.to_ascii_lowercase().replace(['_', '-'], "");
    let fills = match (kind, name.as_str()) {
        ("email", _) => "email",
        ("text", "name" | "fullname" | "nome" | "nomecompleto") => "name",
        ("text", "phone" | "telefone" | "celular" | "tel") => "tel",
        ("text", "company" | "empresa" | "organization") => "organization",
        ("text", "zip" | "postalcode" | "cep") => "postal-code",
        _ => return out,
    };
    let _ = write!(out, " autocomplete=\"{fills}\"");
    if fills == "tel" {
        out.push_str(" inputmode=\"tel\"");
    }
    out
}

fn range(question: &Question, whole: bool) -> String {
    let schema = &question.schema;
    let mut out = format!(" step=\"{}\"", if whole { "1" } else { "any" });
    if let Some(min) = schema.minimum {
        let _ = write!(out, " min=\"{min}\"");
    }
    if let Some(max) = schema.maximum {
        let _ = write!(out, " max=\"{max}\"");
    }
    out
}

fn widget(captcha: &FormCaptcha, texts: &Texts, out: &mut String) {
    let (class, script) = match captcha.provider {
        CaptchaProvider::Turnstile => (
            "cf-turnstile",
            "https://challenges.cloudflare.com/turnstile/v0/api.js",
        ),
        CaptchaProvider::Hcaptcha => ("h-captcha", "https://js.hcaptcha.com/1/api.js"),
    };
    let _ = write!(
        out,
        "<div class=\"field\"><noscript><p class=\"error\">{}</p></noscript><div class=\"{class}\" data-sitekey=\"{}\"></div><script src=\"{script}\" async defer></script></div>",
        texts.script,
        esc(&captcha.site_key)
    );
}

/// A page with a title and a paragraph.
pub(crate) fn message_page(
    form: &HttpForm,
    ans: HttpAnswer,
    title: &str,
    text: &str,
) -> HttpAnswer {
    let main = format!(
        "<div role=\"status\"><h1>{}</h1><p class=\"intro\">{}</p></div>",
        esc(title),
        esc(text)
    );
    whole(form, Texts::of(form), title, &main, ans)
}

/// Black or white, whichever reads better on `color` (WCAG's contrast).
fn ink_on(color: &str) -> &'static str {
    let part = |at: usize| {
        let c = color
            .get(at..at + 2)
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        let c = f64::from(c.unwrap_or(0)) / 255.0;
        if c <= 0.040_45 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let light = 0.2126f64.mul_add(part(1), 0.7152f64.mul_add(part(3), 0.0722 * part(5)));
    if light > 0.179 { "#000" } else { "#fff" }
}

fn whole(
    form: &HttpForm,
    texts: &Texts,
    title: &str,
    main: &str,
    mut ans: HttpAnswer,
) -> HttpAnswer {
    let color = form.color.as_deref().filter(|c| is_color(c));
    let own = color.map_or_else(String::new, |color| {
        format!(":root{{--accent:{color};--ink:{}}}", ink_on(color))
    });
    let logo = form.logo.as_deref().map_or_else(String::new, |logo| {
        format!("<img class=\"logo\" src=\"{}\" alt=\"\">", esc(logo))
    });
    let html = format!(
        "<!doctype html>\n<html lang=\"{}\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>{}</title><style>{STYLE}{own}</style></head><body><main>{logo}{main}</main></body></html>\n",
        texts.lang,
        esc(title)
    );
    let widget = match form.captcha.as_ref().map(|c| c.provider) {
        None => String::new(),
        Some(CaptchaProvider::Turnstile) => {
            let from = "https://challenges.cloudflare.com";
            format!("; script-src {from}; frame-src {from}; connect-src {from}")
        }
        Some(CaptchaProvider::Hcaptcha) => {
            let from = "https://hcaptcha.com https://*.hcaptcha.com";
            format!("; script-src {from}; frame-src {from}; connect-src {from}; font-src {from}")
        }
    };
    let policy = format!(
        "default-src 'none'; style-src 'unsafe-inline'; img-src 'self' https: data:; base-uri 'none'; frame-ancestors 'self'{widget}"
    );
    for (name, value) in [
        ("content-type", "text/html; charset=utf-8"),
        ("cache-control", "no-store"),
        ("content-security-policy", policy.as_str()),
        ("x-content-type-options", "nosniff"),
    ] {
        ans.headers.retain(|(n, _)| !n.eq_ignore_ascii_case(name));
        ans.headers.push((name.to_owned(), value.to_owned()));
    }
    // The body stays as it was, for the log line and the workflow that hears of refusals.
    ans.raw_body = Some(html.into_bytes());
    ans
}

#[cfg(test)]
mod tests {
    use super::{esc, ink_on};

    #[test]
    fn a_text_stays_a_text_and_a_button_is_readable() {
        assert_eq!(
            esc("<a href=\"x\" on='y'>&"),
            "&lt;a href=&quot;x&quot; on=&#39;y&#39;&gt;&amp;"
        );
        assert_eq!((ink_on("#0a4d2f"), ink_on("#ffd400")), ("#fff", "#000"));
    }
}
