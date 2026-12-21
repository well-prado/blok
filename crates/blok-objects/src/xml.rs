//! The little XML S3 speaks: writing answers, and reading the two request bodies the subset has
//! (`CompleteMultipartUpload`, `Delete`). Elements and text only: a DTD is refused, so there is
//! no entity to expand but the five of XML itself and character references.

use crate::S3Error;

/// Text with the characters XML reserves escaped, and those it cannot hold replaced.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\r' => out.push_str("&#13;"),
            '\u{0}'..='\u{8}'
            | '\u{b}'
            | '\u{c}'
            | '\u{e}'..='\u{1f}'
            | '\u{fffe}'
            | '\u{ffff}' => {
                out.push('\u{fffd}');
            }
            c => out.push(c),
        }
    }
    out
}

/// `<name>text</name>`.
pub fn tag(name: &str, text: impl std::fmt::Display) -> String {
    format!("<{name}>{}</{name}>", escape(&text.to_string()))
}

/// `<name>inner</name>`, `inner` being XML already.
pub fn wrap(name: &str, inner: &str) -> String {
    format!("<{name}>{inner}</{name}>")
}

/// A document with the S3 namespace.
pub fn document(root: &str, inner: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<{root} xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">{inner}</{root}>"
    )
}

/// An element opened, or one closed with the text right before its end.
#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    Open(String),
    Close(String, String),
}

fn malformed() -> S3Error {
    S3Error::new(
        400,
        "MalformedXML",
        "The XML you provided was not well-formed or did not validate against our published schema.",
    )
}

/// The elements of a document in order, names without prefix.
pub fn parse(raw: &[u8]) -> Result<Vec<Event>, S3Error> {
    let mut rest = std::str::from_utf8(raw).map_err(|_| malformed())?;
    let (mut events, mut open, mut text) = (Vec::new(), Vec::new(), String::new());
    while let Some(at) = rest.find('<') {
        text.push_str(&unescape(&rest[..at])?);
        rest = &rest[at + 1..];
        let (end, skip) = if rest.starts_with("!--") {
            (rest.find("-->").ok_or_else(malformed)?, 3)
        } else {
            (rest.find('>').ok_or_else(malformed)?, 1)
        };
        let inside = &rest[..end];
        rest = &rest[end + skip..];
        if inside.starts_with("!--") || inside.starts_with('?') {
            continue;
        }
        if inside.starts_with('!') {
            return Err(malformed());
        }
        if let Some(name) = inside.strip_prefix('/') {
            let name = local(name);
            if open.pop().as_deref() != Some(name.as_str()) {
                return Err(malformed());
            }
            events.push(Event::Close(name, std::mem::take(&mut text)));
            continue;
        }
        let name = local(inside.trim_end_matches('/'));
        text.clear();
        events.push(Event::Open(name.clone()));
        if inside.ends_with('/') {
            events.push(Event::Close(name, String::new()));
        } else {
            open.push(name);
        }
    }
    if open.is_empty() && !events.is_empty() {
        Ok(events)
    } else {
        Err(malformed())
    }
}

fn local(tag: &str) -> String {
    let name = tag.split_ascii_whitespace().next().unwrap_or_default();
    name.rsplit(':').next().unwrap_or_default().to_owned()
}

fn unescape(text: &str) -> Result<String, S3Error> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let end = at + rest[at..].find(';').ok_or_else(malformed)?;
        let name = &rest[at + 1..end];
        out.push(match name {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            _ => {
                let code = match name.strip_prefix("#x") {
                    Some(digits) => u32::from_str_radix(digits, 16).ok(),
                    None => name.strip_prefix('#').and_then(|d| d.parse().ok()),
                };
                code.and_then(char::from_u32).ok_or_else(malformed)?
            }
        });
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_it_writes() {
        let key = "a&b <c> \"d\" 'é'";
        let doc = document(
            "Delete",
            &format!("<Object>{}</Object><Quiet/>", tag("Key", key)),
        );
        let events = parse(doc.as_bytes()).unwrap();
        assert!(events.contains(&Event::Close("Key".into(), key.into())));
        assert!(events.contains(&Event::Close("Quiet".into(), String::new())));
        assert_eq!(
            parse(b"<a>&#x41;&#66;</a>").unwrap()[1],
            Event::Close("a".into(), "AB".into())
        );
    }

    #[test]
    fn refuses_what_is_not_well_formed() {
        for bad in [
            "",
            "text",
            "<a>",
            "<a></b>",
            "<a>&nope;</a>",
            "<!DOCTYPE a [<!ENTITY x 'y'>]><a>&x;</a>",
            "<a",
        ] {
            assert!(parse(bad.as_bytes()).is_err(), "{bad}");
        }
    }
}
