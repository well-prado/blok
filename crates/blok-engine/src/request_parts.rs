//! What `http/request@1` sends and takes beside text and JSON: a file as the body, a form with
//! files, an answer kept as a file (BLOK-483), and a key in the query that nothing shows
//! (BLOK-484).
//!
//! A file is `{ contentBase64, contentType?, filename? }`, as in `zip/create@1` and the catalog.
//! One a route received in a form (`{ base64, contentType, filename, size }`) is taken as it is,
//! and an answer kept as a file goes straight into the next request.

use std::fmt::Write as _;

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::redact::REDACTED;
use crate::stdlib::{decode, encode};
use crate::stdlib_tokens::{escape, unescape_path};

/// The most bytes of files a request sends, or takes back when the step names no `maxBytes`:
/// 10 MB, whose base64 still fits the 16 MiB a step may hand to a worker.
pub(crate) const MAX_FILE_BYTES: usize = 10 * 1024 * 1024;
const BYTES: &str = "application/octet-stream";
/// A secret shorter than this is hidden only where it is the whole text, or half of every text
/// would go.
const INSIDE_FROM: usize = 6;

/// Why a body could not be made; nothing was sent.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum BadBody {
    TooLarge,
    Wrong(String),
}

/// Bytes to send and their `content-type`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Body {
    pub(crate) bytes: Vec<u8>,
    pub(crate) kind: String,
    /// The type holds the form's boundary, so no header of the step may take its place.
    pub(crate) own_kind: bool,
}

impl Body {
    fn new(bytes: Vec<u8>, kind: &str) -> Self {
        Self {
            bytes,
            kind: kind.to_owned(),
            own_kind: false,
        }
    }
}

/// The body a step's `body`, `file` or `form` asks for; more than one of them is a mistake.
pub(crate) fn body(input: &Value) -> Result<Option<Body>, BadBody> {
    let given = |key: &str| input.get(key).filter(|v| !v.is_null());
    match (given("body"), given("file"), given("form")) {
        (None, None, None) => Ok(None),
        (Some(Value::String(text)), None, None) => Ok(Some(Body::new(
            text.clone().into_bytes(),
            "text/plain; charset=utf-8",
        ))),
        (Some(value), None, None) => Ok(Some(Body::new(
            value.to_string().into_bytes(),
            "application/json",
        ))),
        (None, Some(value), None) => {
            let file = file(value).ok_or_else(|| {
                BadBody::Wrong("The file has no contentBase64 (or base64).".to_owned())
            })??;
            within(file.bytes.len())?;
            Ok(Some(Body::new(file.bytes, &file.kind)))
        }
        (None, None, Some(Value::Object(fields))) => form(fields).map(Some),
        (None, None, Some(_)) => Err(BadBody::Wrong("form is an object of fields.".to_owned())),
        _ => Err(BadBody::Wrong(
            "Give the request one of body, file and form.".to_owned(),
        )),
    }
}

fn within(size: usize) -> Result<(), BadBody> {
    if size > MAX_FILE_BYTES {
        return Err(BadBody::TooLarge);
    }
    Ok(())
}

struct File {
    bytes: Vec<u8>,
    kind: String,
    name: Option<String>,
}

/// `value` as a file, when it is one: an object with `contentBase64` or `base64`.
fn file(value: &Value) -> Option<Result<File, BadBody>> {
    let text = |key: &str| value.get(key).and_then(Value::as_str);
    let content = text("contentBase64").or_else(|| text("base64"))?;
    // Counted before decoding, so an oversized one costs nothing.
    if content.len() / 4 * 3 > MAX_FILE_BYTES + 3 {
        return Some(Err(BadBody::TooLarge));
    }
    let Some(bytes) = decode(content, "base64").or_else(|| decode(content, "base64url")) else {
        let why = "The file's contentBase64 is not base64.";
        return Some(Err(BadBody::Wrong(why.to_owned())));
    };
    let kind = text("contentType").unwrap_or(BYTES);
    if kind.chars().any(char::is_control) {
        let why = "The file's contentType is not a media type.";
        return Some(Err(BadBody::Wrong(why.to_owned())));
    }
    Some(Ok(File {
        bytes,
        kind: kind.to_owned(),
        name: text("filename").map(str::to_owned),
    }))
}

/// One part of a form: its head and its bytes.
type Part = (String, Vec<u8>);

/// `multipart/form-data` (RFC 7578). A list repeats its field. Files go after the text fields,
/// which a form that signs its upload (S3's) asks for.
fn form(fields: &Map<String, Value>) -> Result<Body, BadBody> {
    let (mut texts, mut files): (Vec<Part>, Vec<Part>) = (Vec::new(), Vec::new());
    for (name, value) in fields {
        let one = std::slice::from_ref(value);
        for value in value.as_array().map_or(one, Vec::as_slice) {
            let field = format!("Content-Disposition: form-data; name=\"{}\"", quoted(name));
            match (value, file(value)) {
                (Value::Null, _) => {}
                (_, Some(file)) => {
                    let file = file?;
                    let filename = quoted(file.name.as_deref().unwrap_or("file"));
                    let kind = file.kind;
                    let head = format!("{field}; filename=\"{filename}\"\r\nContent-Type: {kind}");
                    files.push((head, file.bytes));
                }
                (Value::String(text), None) => texts.push((field, text.clone().into_bytes())),
                (value, None) => texts.push((field, value.to_string().into_bytes())),
            }
        }
    }
    texts.append(&mut files);
    within(texts.iter().map(|(_, bytes)| bytes.len()).sum())?;
    let boundary = boundary(&texts);
    let mut bytes = Vec::new();
    for (head, content) in &texts {
        bytes.extend_from_slice(format!("--{boundary}\r\n{head}\r\n\r\n").as_bytes());
        bytes.extend_from_slice(content);
        bytes.extend_from_slice(b"\r\n");
    }
    bytes.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    Ok(Body {
        bytes,
        kind: format!("multipart/form-data; boundary={boundary}"),
        own_kind: true,
    })
}

/// A boundary made of the parts themselves: a retry sends the same bytes, so a receiver that
/// compares a repeat under one idempotency key sees no difference, and no part can hold it.
fn boundary(parts: &[Part]) -> String {
    let mut hash = Sha256::new();
    for (head, content) in parts {
        hash.update(head.as_bytes());
        hash.update(content.len().to_le_bytes());
        hash.update(content);
    }
    let mut text = "blok-".to_owned();
    for byte in hash.finalize().iter().take(16) {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// A name inside quotes in a part's head, escaped as browsers do, so it cannot end the line.
fn quoted(name: &str) -> String {
    name.replace('"', "%22")
        .replace('\r', "%0D")
        .replace('\n', "%0A")
}

/// An answer's bytes as a file: its type, and its name when the answer or the address says one.
pub(crate) fn answer_file(bytes: &[u8], headers: &Map<String, Value>, url: &str) -> Value {
    let header = |name: &str| headers.get(name).and_then(Value::as_str);
    let mut file = json!({
        "contentBase64": encode(bytes, "base64"),
        "contentType": header("content-type").unwrap_or(BYTES),
        "size": bytes.len(),
    });
    let name = header("content-disposition")
        .and_then(disposition_name)
        .or_else(|| address_name(url));
    if let Some(name) = name {
        file["filename"] = Value::String(name);
    }
    file
}

/// The file name of a `Content-Disposition`: `filename*` (UTF-8, percent-encoded) before
/// `filename`.
fn disposition_name(header: &str) -> Option<String> {
    let param = |wanted: &str| {
        params(header)
            .into_iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(wanted))
            .map(|(_, value)| value)
    };
    let extended = param("filename*").and_then(|value| {
        let (charset, rest) = value.split_once('\'')?;
        let (_, name) = rest.split_once('\'')?;
        charset
            .eq_ignore_ascii_case("utf-8")
            .then(|| unescape_path(name))?
    });
    bare_name(&extended.or_else(|| param("filename"))?)
}

/// The `name=value` pairs of a header, a `;` inside quotes belonging to its value.
fn params(header: &str) -> Vec<(String, String)> {
    let (mut all, mut now, mut inside, mut escaped) = (Vec::new(), String::new(), false, false);
    for c in header.chars() {
        match c {
            _ if escaped => {
                now.push(c);
                escaped = false;
            }
            '\\' if inside => escaped = true,
            '"' => inside = !inside,
            ';' if !inside => all.push(std::mem::take(&mut now)),
            _ => now.push(c),
        }
    }
    all.push(now);
    all.iter()
        .filter_map(|pair| pair.split_once('='))
        .map(|(name, value)| (name.trim().to_owned(), value.trim().to_owned()))
        .collect()
}

/// The last part of an address's path, when it looks like a file's name.
fn address_name(url: &str) -> Option<String> {
    let path = url.split(['?', '#']).next()?;
    let (_, after) = path.split_once("://")?;
    let (_, last) = after.rsplit_once('/')?;
    bare_name(&unescape_path(last)?).filter(|name| name.contains('.'))
}

/// A name with no folder in it: what a stranger's answer says never climbs out of one.
fn bare_name(name: &str) -> Option<String> {
    let last = name.rsplit(['/', '\\']).next()?.trim();
    let plain = !last.is_empty() && last != "." && last != "..";
    (plain && !last.chars().any(char::is_control)).then(|| last.to_owned())
}

/// Hides the values a request sent in its query from what the receiver answers: many echo the
/// address back (the link to the next page), and the run keeps an answer.
pub(crate) struct Hidden(Vec<String>);

impl Hidden {
    pub(crate) fn new(sent: &[(String, String)]) -> Self {
        let mut all = Vec::new();
        for (_, secret) in sent.iter().filter(|(_, secret)| !secret.is_empty()) {
            let encoded = escape(secret);
            // As a form writes it, which is how the request itself was sent.
            let form = encoded.replace("%20", "+").replace('~', "%7E");
            all.extend([form.replace("%2A", "*"), encoded, secret.clone()]);
        }
        all.sort_by_key(|text| std::cmp::Reverse(text.len()));
        all.dedup();
        Self(all)
    }

    pub(crate) fn text(&self, text: &mut String) {
        for secret in &self.0 {
            if text == secret {
                REDACTED.clone_into(text);
            } else if secret.len() >= INSIDE_FROM && text.contains(secret.as_str()) {
                *text = text.replace(secret.as_str(), REDACTED);
            }
        }
    }

    pub(crate) fn value(&self, value: &mut Value) {
        if self.0.is_empty() {
            return;
        }
        match value {
            Value::String(text) => self.text(text),
            Value::Array(items) => items.iter_mut().for_each(|item| self.value(item)),
            Value::Object(map) => map.values_mut().for_each(|item| self.value(item)),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sent(input: &Value) -> (String, String) {
        let body = body(input).unwrap().unwrap();
        (body.kind, String::from_utf8_lossy(&body.bytes).into_owned())
    }

    #[test]
    fn a_file_goes_as_it_is_whatever_node_or_route_gave_it() {
        for file in [
            json!({ "contentBase64": "b2zDoQ==", "contentType": "text/plain", "filename": "a.txt" }),
            json!({ "base64": "b2zDoQ==", "contentType": "text/plain", "filename": "a.txt", "size": 4 }),
        ] {
            let (kind, text) = sent(&json!({ "file": file }));
            assert_eq!((kind.as_str(), text.as_str()), ("text/plain", "olá"));
        }
        let (kind, _) = sent(&json!({ "file": { "contentBase64": "" } }));
        assert_eq!(kind, BYTES);
    }

    #[test]
    fn a_form_sends_its_texts_then_its_files_and_the_same_bytes_every_time() {
        let input = json!({ "form": {
            "a": { "contentBase64": "UE5H", "contentType": "image/png", "filename": "x\"\r\nEvil: 1.png" },
            "key": "photos/1", "n": 3, "skip": null, "tags": ["p", "q"], "meta": { "k": true }
        } });
        let (kind, text) = sent(&input);
        let boundary = kind.strip_prefix("multipart/form-data; boundary=").unwrap();
        let part = |head: &str, body: &str| {
            format!("--{boundary}\r\nContent-Disposition: form-data; {head}\r\n\r\n{body}\r\n")
        };
        let expected = [
            part("name=\"key\"", "photos/1"),
            part("name=\"meta\"", "{\"k\":true}"),
            part("name=\"n\"", "3"),
            part("name=\"tags\"", "p"),
            part("name=\"tags\"", "q"),
            part(
                "name=\"a\"; filename=\"x%22%0D%0AEvil: 1.png\"\r\nContent-Type: image/png",
                "PNG",
            ),
            format!("--{boundary}--\r\n"),
        ];
        assert_eq!(text, expected.concat());
        assert_eq!(
            sent(&input),
            (kind.clone(), text),
            "a retry is the same request"
        );
    }

    #[test]
    fn a_wrong_or_oversized_body_is_refused_before_it_is_sent() {
        let big = "A".repeat((MAX_FILE_BYTES + 4) / 3 * 4 + 8);
        let half = json!({ "contentBase64": "A".repeat(MAX_FILE_BYTES / 3 * 2 + 8 - (MAX_FILE_BYTES / 3 * 2) % 4) });
        assert_eq!(
            body(&json!({ "file": { "contentBase64": big } })),
            Err(BadBody::TooLarge)
        );
        let both = json!({ "form": { "a": half, "b": half, "c": half } });
        assert_eq!(body(&both), Err(BadBody::TooLarge), "counted together");
        for wrong in [
            json!({ "file": { "contentBase64": "%%" } }),
            json!({ "file": { "filename": "a" } }),
            json!({ "file": { "contentBase64": "", "contentType": "a\r\nb: c" } }),
            json!({ "file": { "contentBase64": "" }, "body": 1 }),
            json!({ "form": [1] }),
        ] {
            assert!(matches!(body(&wrong), Err(BadBody::Wrong(_))), "{wrong}");
        }
    }

    #[test]
    fn a_kept_answer_says_its_type_and_its_name() {
        let name = |disposition: Option<&str>, url: &str| {
            let mut headers = Map::new();
            if let Some(said) = disposition {
                headers.insert("content-disposition".to_owned(), json!(said));
            }
            answer_file(b"x", &headers, url)["filename"].clone()
        };
        let at = "https://x.test/files/nota%20fiscal.pdf?v=1.2";
        assert_eq!(name(None, at), "nota fiscal.pdf");
        assert_eq!(name(None, "https://x.test/files/12"), Value::Null);
        assert_eq!(name(None, "https://x.test"), Value::Null);
        let said = "attachment; filename=\"a; b.txt\"";
        assert_eq!(name(Some(said), at), "a; b.txt");
        let both = "attachment; filename=\"ola.txt\"; filename*=UTF-8''ol%C3%A1.txt";
        assert_eq!(name(Some(both), at), "olá.txt");
        let climbs = "attachment; filename=\"../../etc/passwd\"";
        assert_eq!(name(Some(climbs), at), "passwd");
        assert_eq!(
            name(Some("attachment; filename=\"..\""), at),
            "nota fiscal.pdf"
        );
    }

    #[test]
    fn a_secret_is_hidden_in_every_form_an_answer_echoes_it() {
        let hidden = Hidden::new(&[("key".to_owned(), "a b/c+d".to_owned())]);
        let mut value = json!({ "raw": "a b/c+d", "next": ["https://x.test/?key=a%20b%2Fc%2Bd&page=2",
            "https://x.test/?key=a+b%2Fc%2Bd"], "n": 1 });
        hidden.value(&mut value);
        assert_eq!(
            value,
            json!({ "raw": REDACTED, "next": [format!("https://x.test/?key={REDACTED}&page=2"),
                format!("https://x.test/?key={REDACTED}")], "n": 1 })
        );
        // A short one would take half of every text with it.
        let mut value = json!(["on", "one"]);
        Hidden::new(&[("k".to_owned(), "on".to_owned())]).value(&mut value);
        assert_eq!(value, json!([REDACTED, "one"]));
    }
}
