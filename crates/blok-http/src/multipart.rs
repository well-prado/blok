//! Zero-dependency RFC 7578 `multipart/form-data` parser for `blok-http`.
//!
//! Converts incoming multipart payloads into a JSON object:
//! - Text fields (`name="title"`) become `"title": "value"`
//! - File parts (`name="file"; filename="a.png"`) become
//!   `"file": { "filename": "a.png", "contentType": "image/png", "size": 123, "base64": "..." }`.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use serde_json::{Map, Value, json};

/// Parses a `multipart/form-data` body given its `Content-Type` header.
pub fn parse_multipart_form_data(content_type: &str, raw: &[u8]) -> Option<Value> {
    let boundary = extract_boundary(content_type)?;
    let delimiter = format!("--{boundary}").into_bytes();
    let mut map = Map::new();

    for part in split_multipart_parts(raw, &delimiter) {
        if let Some((name, val)) = parse_part(part) {
            insert_or_append(&mut map, name, val);
        }
    }
    Some(Value::Object(map))
}

fn extract_boundary(content_type: &str) -> Option<String> {
    for param in content_type.split(';').skip(1) {
        let trimmed = param.trim();
        if let Some((k, v)) = trimmed.split_once('=')
            && k.trim().eq_ignore_ascii_case("boundary")
        {
            let clean = v.trim().trim_matches('"').trim();
            if !clean.is_empty() {
                return Some(clean.to_owned());
            }
        }
    }
    None
}

fn split_multipart_parts<'a>(raw: &'a [u8], delimiter: &[u8]) -> Vec<&'a [u8]> {
    let mut positions = Vec::new();
    let mut i = 0;
    while i + delimiter.len() <= raw.len() {
        if &raw[i..i + delimiter.len()] == delimiter {
            positions.push(i);
            i += delimiter.len();
        } else {
            i += 1;
        }
    }
    let mut parts = Vec::new();
    for pair in positions.windows(2) {
        let mut start = pair[0] + delimiter.len();
        let mut end = pair[1];
        if start + 2 <= end && &raw[start..start + 2] == b"--" {
            break;
        }
        if start + 2 <= end && &raw[start..start + 2] == b"\r\n" {
            start += 2;
        } else if start < end && raw[start] == b'\n' {
            start += 1;
        }
        if end >= start + 2 && &raw[end - 2..end] == b"\r\n" {
            end -= 2;
        } else if end > start && raw[end - 1] == b'\n' {
            end -= 1;
        }
        if start <= end {
            parts.push(&raw[start..end]);
        }
    }
    parts
}

fn parse_part(part: &[u8]) -> Option<(String, Value)> {
    let (hdr_bytes, body) = split_headers_body(part)?;
    let hdr_str = String::from_utf8_lossy(hdr_bytes);
    let mut field_name = None;
    let mut filename = None;
    let mut part_ct = "application/octet-stream".to_owned();

    for line in hdr_str.lines() {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim();
            if key.eq_ignore_ascii_case("content-disposition") {
                field_name = extract_quoted_param(v, "name");
                filename = extract_quoted_param(v, "filename");
            } else if key.eq_ignore_ascii_case("content-type") {
                let ct = v.trim();
                if !ct.is_empty() {
                    ct.clone_into(&mut part_ct);
                }
            }
        }
    }
    let name = field_name?;
    let val = if let Some(fname) = filename {
        json!({
            "filename": fname,
            "contentType": part_ct,
            "size": body.len(),
            "base64": B64.encode(body),
        })
    } else {
        Value::String(String::from_utf8_lossy(body).into_owned())
    };
    Some((name, val))
}

fn split_headers_body(part: &[u8]) -> Option<(&[u8], &[u8])> {
    if let Some(pos) = part.windows(4).position(|w| w == b"\r\n\r\n") {
        return Some((&part[..pos], &part[pos + 4..]));
    }
    if let Some(pos) = part.windows(2).position(|w| w == b"\n\n") {
        return Some((&part[..pos], &part[pos + 2..]));
    }
    None
}

fn extract_quoted_param(header: &str, key: &str) -> Option<String> {
    split_params(header).skip(1).find_map(|seg| {
        let (k, v) = seg.trim().split_once('=')?;
        k.trim()
            .eq_ignore_ascii_case(key)
            .then(|| v.trim().trim_matches('"').to_owned())
    })
}

/// The parts of a header between semicolons, but not the ones inside quotes: a file may be
/// called `a;b.txt`.
fn split_params(header: &str) -> impl Iterator<Item = &str> {
    let mut quoted = false;
    header.split(move |c| {
        quoted ^= c == '"';
        c == ';' && !quoted
    })
}

/// Adds a field to a form or a query: a name that comes again makes a list of its values.
pub fn insert_or_append(map: &mut Map<String, Value>, key: String, val: Value) {
    match map.get_mut(&key) {
        None => {
            map.insert(key, val);
        }
        Some(Value::Array(arr)) => arr.push(val),
        Some(prev) => {
            let first = prev.take();
            *prev = Value::Array(vec![first, val]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_text_fields_and_binary_file_parts() {
        let ct = "multipart/form-data; boundary=----BlokBoundary";
        let payload = b"------BlokBoundary\r\n\
Content-Disposition: form-data; name=\"entity_type\"\r\n\r\n\
ISSUE_ATTACHMENT\r\n\
------BlokBoundary\r\n\
Content-Disposition: form-data; name=\"asset\"; filename=\"hello.txt\"\r\n\
Content-Type: text/plain\r\n\r\n\
hello blok\r\n\
------BlokBoundary--\r\n";
        let parsed = parse_multipart_form_data(ct, payload).unwrap();
        assert_eq!(parsed["entity_type"], "ISSUE_ATTACHMENT");
        assert_eq!(parsed["asset"]["filename"], "hello.txt");
        assert_eq!(parsed["asset"]["contentType"], "text/plain");
        assert_eq!(parsed["asset"]["size"], 10);
        assert_eq!(parsed["asset"]["base64"], B64.encode(b"hello blok"));
    }

    #[test]
    fn a_file_name_keeps_its_semicolons() {
        let header = "form-data; name=\"asset\"; filename=\"notes; name=x.txt\"";
        let read = |key| extract_quoted_param(header, key);
        assert_eq!(read("name").as_deref(), Some("asset"));
        assert_eq!(read("filename").as_deref(), Some("notes; name=x.txt"));
        let bare = extract_quoted_param("form-data; name=a; filename=b.txt", "filename");
        assert_eq!(bare.as_deref(), Some("b.txt"));
    }
}
