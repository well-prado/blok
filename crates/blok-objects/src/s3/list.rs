//! `ListObjectsV2`, and the older `ListObjects` with a marker.

use std::sync::Arc;

use axum::response::Response;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

use super::{Call, Result, Service, iso, quoted, xml_response};
use crate::S3Error;
use crate::index::{From, ObjectIndex};
use crate::model::Object;
use crate::sigv4::encode_path;
use crate::xml::{tag, wrap};

const MAX_KEYS: usize = 1000;

/// A page of a listing.
#[derive(Debug, Default)]
struct Page {
    objects: Vec<Object>,
    prefixes: Vec<String>,
    /// The last key or prefix answered, when there is more after it.
    next: Option<Mark>,
}

/// Where the next page starts: after a key, or after everything under a prefix.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Mark {
    Key(String),
    Prefix(String),
}

impl Mark {
    fn text(&self) -> &str {
        match self {
            Self::Key(text) | Self::Prefix(text) => text,
        }
    }

    fn token(&self) -> String {
        let kind = if matches!(self, Self::Key(_)) {
            'K'
        } else {
            'P'
        };
        URL_SAFE_NO_PAD.encode(format!("{kind}{}", self.text()))
    }

    fn from_token(token: &str) -> Result<Self> {
        let bad = || S3Error::invalid("The continuation token provided is incorrect.");
        let raw = URL_SAFE_NO_PAD.decode(token).map_err(|_| bad())?;
        let text = String::from_utf8(raw).map_err(|_| bad())?;
        match text.split_at_checked(1) {
            Some(("K", key)) => Ok(Self::Key(key.to_owned())),
            Some(("P", prefix)) => Ok(Self::Prefix(prefix.to_owned())),
            _ => Err(bad()),
        }
    }

    /// `None` when nothing can come after it.
    fn start(&self) -> Option<From> {
        match self {
            Self::Key(key) => Some(From::After(key.clone())),
            Self::Prefix(prefix) => after_prefix(prefix).map(From::At),
        }
    }
}

/// The first text in byte order that is after every text starting with `prefix`.
fn after_prefix(prefix: &str) -> Option<String> {
    let mut text = prefix.to_owned();
    while let Some(last) = text.pop() {
        // Steps over the surrogates, which are not characters.
        let next = (u32::from(last) + 1..=u32::from(char::MAX)).find_map(char::from_u32);
        if let Some(next) = next {
            text.push(next);
            return Some(text);
        }
    }
    None
}

struct Ask<'a> {
    bucket: &'a str,
    prefix: &'a str,
    delimiter: &'a str,
    max: usize,
    after: Option<Mark>,
}

/// Walks the keys in order, jumping over what is under a common prefix.
async fn page(index: &Arc<dyn ObjectIndex>, ask: Ask<'_>) -> Result<Page> {
    let mut page = Page::default();
    let until = after_prefix(ask.prefix);
    let mut from = match &ask.after {
        // A mark before the prefix changes nothing.
        Some(mark) if mark.text() >= ask.prefix => mark.start(),
        _ => Some(From::At(ask.prefix.to_owned())),
    };
    let mut last: Option<Mark> = None;
    while let Some(start) = from.take() {
        let limit = if ask.delimiter.is_empty() {
            ask.max - page.objects.len() + 1
        } else {
            MAX_KEYS
        };
        let rows = index
            .scan(
                ask.bucket,
                &start,
                until.as_deref(),
                u32::try_from(limit).unwrap_or(u32::MAX),
            )
            .await?;
        let full = rows.len() == limit;
        for object in rows {
            if let Some(Mark::Prefix(p)) = &last
                && object.key.starts_with(p.as_str())
            {
                from = after_prefix(p).map(From::At);
                continue;
            }
            if page.objects.len() + page.prefixes.len() == ask.max {
                page.next = last;
                return Ok(page);
            }
            let rest = &object.key[ask.prefix.len()..];
            let folder = (!ask.delimiter.is_empty())
                .then(|| rest.find(ask.delimiter))
                .flatten();
            if let Some(at) = folder {
                let end = ask.prefix.len() + at + ask.delimiter.len();
                let prefix = object.key[..end].to_owned();
                from = after_prefix(&prefix).map(From::At);
                last = Some(Mark::Prefix(prefix.clone()));
                page.prefixes.push(prefix);
            } else {
                from = Some(From::After(object.key.clone()));
                last = Some(Mark::Key(object.key.clone()));
                page.objects.push(object);
            }
        }
        if !full {
            break;
        }
    }
    Ok(page)
}

/// The request's parameters.
#[derive(Debug)]
struct Query<'a> {
    v2: bool,
    max: usize,
    /// Names are answered percent-encoded.
    url: bool,
    prefix: &'a str,
    delimiter: &'a str,
    /// `start-after`, or the older `marker`.
    start: Option<&'a str>,
    token: Option<&'a str>,
}

impl<'a> Query<'a> {
    fn of(call: &'a Call) -> Result<Self> {
        let v2 = match call.param("list-type") {
            Some("2") => true,
            None => false,
            Some(_) => return Err(S3Error::invalid("list-type must be 2.")),
        };
        let max = match call.param("max-keys").filter(|m| !m.is_empty()) {
            Some(text) => text
                .parse::<usize>()
                .map_err(|_| S3Error::invalid("max-keys must be a number."))?
                .min(MAX_KEYS),
            None => MAX_KEYS,
        };
        let url = match call.param("encoding-type") {
            None | Some("") => false,
            Some("url") => true,
            Some(_) => return Err(S3Error::invalid("encoding-type must be url.")),
        };
        Ok(Self {
            v2,
            max,
            url,
            prefix: call.param("prefix").unwrap_or_default(),
            delimiter: call.param("delimiter").unwrap_or_default(),
            start: call
                .param(if v2 { "start-after" } else { "marker" })
                .filter(|s| !s.is_empty()),
            token: call.param("continuation-token").filter(|_| v2),
        })
    }

    fn after(&self) -> Result<Option<Mark>> {
        if let Some(token) = self.token {
            return Mark::from_token(token).map(Some);
        }
        Ok(self.start.map(|s| {
            // A marker that is a common prefix comes from `NextMarker`: go on after all of it.
            if !self.v2 && !self.delimiter.is_empty() && s.ends_with(self.delimiter) {
                Mark::Prefix(s.to_owned())
            } else {
                Mark::Key(s.to_owned())
            }
        }))
    }

    fn name(&self, text: &str) -> String {
        if self.url {
            encode_path(text)
        } else {
            text.to_owned()
        }
    }

    fn answer(&self, bucket: &str, page: &Page) -> String {
        let name = |text: &str| self.name(text);
        let mut out =
            tag("Name", bucket) + &tag("Prefix", name(self.prefix)) + &tag("MaxKeys", self.max);
        if !self.delimiter.is_empty() {
            out += &tag("Delimiter", name(self.delimiter));
        }
        if self.url {
            out += &tag("EncodingType", "url");
        }
        out += &tag("IsTruncated", page.next.is_some());
        let next = page.next.as_ref();
        out += &if self.v2 {
            tag("KeyCount", page.objects.len() + page.prefixes.len())
                + &optional("ContinuationToken", self.token)
                + &optional("StartAfter", self.start.map(name).as_deref())
                + &optional("NextContinuationToken", next.map(Mark::token).as_deref())
        } else {
            tag("Marker", self.start.map(name).unwrap_or_default())
                + &optional("NextMarker", next.map(|m| name(m.text())).as_deref())
        };
        for object in &page.objects {
            out += &contents(object, &name(&object.key));
        }
        for prefix in &page.prefixes {
            out += &wrap("CommonPrefixes", &tag("Prefix", name(prefix)));
        }
        out
    }
}

impl Service {
    pub(super) async fn list_objects(&self, call: &Call, bucket: &str) -> Result<Response> {
        self.known_bucket(bucket).await?;
        let query = Query::of(call)?;
        let ask = Ask {
            bucket,
            prefix: query.prefix,
            delimiter: query.delimiter,
            max: query.max,
            after: query.after()?,
        };
        let page = if query.max == 0 {
            Page::default()
        } else {
            page(&self.index, ask).await?
        };
        let out = query.answer(bucket, &page);
        Ok(xml_response("ListBucketResult", &out))
    }
}

fn optional(name: &str, text: Option<&str>) -> String {
    text.map(|t| tag(name, t)).unwrap_or_default()
}

fn contents(object: &Object, key: &str) -> String {
    format!(
        "<Contents>{}{}{}{}{}</Contents>",
        tag("Key", key),
        tag("LastModified", iso(object.modified_ms)),
        tag("ETag", quoted(&object.etag)),
        tag("Size", object.size),
        tag("StorageClass", "STANDARD"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_text_after_a_prefix() {
        assert_eq!(after_prefix("a/").as_deref(), Some("a0"));
        assert_eq!(after_prefix("\u{d7ff}").as_deref(), Some("\u{e000}"));
        assert_eq!(after_prefix("a\u{10ffff}").as_deref(), Some("b"));
        assert_eq!(after_prefix(""), None);
    }

    #[test]
    fn a_token_comes_back() {
        for mark in [Mark::Key("a/é".into()), Mark::Prefix("a/".into())] {
            assert_eq!(Mark::from_token(&mark.token()).unwrap(), mark);
        }
        for bad in ["", "!", "Wg"] {
            assert!(Mark::from_token(bad).is_err(), "{bad}");
        }
    }
}
