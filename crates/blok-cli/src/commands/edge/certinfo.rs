//! What the edge shows about a certificate file: its DNS names (the hosts it is served for when
//! the config lists none) and when it expires. A few lines of DER reading; the full checks are
//! `blok_router::CertTable`'s.

use base64::Engine as _;
use chrono::{DateTime, NaiveDateTime, Utc};

/// The names and expiry of a leaf certificate.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CertInfo {
    pub dns_names: Vec<String>,
    pub not_after: Option<DateTime<Utc>>,
}

/// The DER of the first `CERTIFICATE` block of a PEM file.
pub fn first_cert_der(pem: &[u8]) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(pem).ok()?;
    let start = text.find("-----BEGIN CERTIFICATE-----")? + "-----BEGIN CERTIFICATE-----".len();
    let end = start + text[start..].find("-----END CERTIFICATE-----")?;
    let b64: String = text[start..end]
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    base64::engine::general_purpose::STANDARD.decode(b64).ok()
}

/// One DER element: its tag, its content, and what follows it.
fn element(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = input.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (len, rest) = if first < 0x80 {
        (usize::from(first), rest)
    } else {
        let n = usize::from(first & 0x7f);
        if n == 0 || n > 4 || rest.len() < n {
            return None;
        }
        let len = rest[..n]
            .iter()
            .fold(0usize, |acc, b| (acc << 8) | usize::from(*b));
        (len, &rest[n..])
    };
    if rest.len() < len {
        return None;
    }
    Some((tag, &rest[..len], &rest[len..]))
}

const SEQUENCE: u8 = 0x30;
const SAN_OID: &[u8] = &[0x55, 0x1d, 0x11];

/// Reads the leaf's validity end and its `subjectAltName` DNS names.
pub fn parse(der: &[u8]) -> Option<CertInfo> {
    let (SEQUENCE, cert, _) = element(der)? else {
        return None;
    };
    let (SEQUENCE, tbs, _) = element(cert)? else {
        return None;
    };
    let mut rest = tbs;
    // version [0] is optional; serial, signature algorithm and issuer come next.
    if rest.first() == Some(&0xa0) {
        rest = element(rest)?.2;
    }
    for _ in 0..3 {
        rest = element(rest)?.2;
    }
    let (SEQUENCE, validity, after) = element(rest)? else {
        return None;
    };
    let (_, _, not_after) = element(validity)?;
    let not_after = element(not_after).and_then(|(tag, raw, _)| time(tag, raw));
    // subject and subject public key, then the optional fields up to the extensions [3].
    let mut rest = element(element(after)?.2)?.2;
    let mut dns_names = Vec::new();
    while let Some((tag, content, next)) = element(rest) {
        if tag == 0xa3 {
            dns_names = san_names(content).unwrap_or_default();
        }
        rest = next;
    }
    Some(CertInfo {
        dns_names,
        not_after,
    })
}

fn san_names(extensions: &[u8]) -> Option<Vec<String>> {
    let (SEQUENCE, mut list, _) = element(extensions)? else {
        return None;
    };
    while let Some((_, ext, next)) = element(list) {
        let (oid_tag, oid, mut fields) = element(ext)?;
        if oid_tag == 0x06 && oid == SAN_OID {
            if fields.first() == Some(&0x01) {
                fields = element(fields)?.2;
            }
            let (0x04, value, _) = element(fields)? else {
                return None;
            };
            let (SEQUENCE, mut names, _) = element(value)? else {
                return None;
            };
            let mut out = Vec::new();
            while let Some((tag, name, next)) = element(names) {
                if tag == 0x82 {
                    out.push(String::from_utf8_lossy(name).into_owned());
                }
                names = next;
            }
            return Some(out);
        }
        list = next;
    }
    None
}

/// `UTCTime` (`YYMMDDHHMMSSZ`) or `GeneralizedTime` (`YYYYMMDDHHMMSSZ`).
fn time(tag: u8, raw: &[u8]) -> Option<DateTime<Utc>> {
    let text = std::str::from_utf8(raw).ok()?.strip_suffix('Z')?;
    let full = match tag {
        0x17 => {
            let yy: u32 = text.get(..2)?.parse().ok()?;
            let century = if yy >= 50 { "19" } else { "20" };
            format!("{century}{text}")
        }
        0x18 => text.to_owned(),
        _ => return None,
    };
    NaiveDateTime::parse_from_str(&full, "%Y%m%d%H%M%S")
        .ok()
        .map(|t| t.and_utc())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_and_lengths() {
        let t = time(0x17, b"491231235959Z").map(|t| t.to_rfc3339());
        assert_eq!(t.as_deref(), Some("2049-12-31T23:59:59+00:00"));
        let t = time(0x18, b"20991231235959Z").map(|t| t.to_rfc3339());
        assert_eq!(t.as_deref(), Some("2099-12-31T23:59:59+00:00"));
        assert_eq!(time(0x17, b"garbage"), None);
        assert_eq!(
            element(&[0x30, 0x81, 0x01, 0xff]),
            Some((0x30, &[0xff][..], &[][..]))
        );
        assert_eq!(element(&[0x30, 0x05, 0x00]), None);
        assert_eq!(parse(&[0x30, 0x00]), None);
    }
}
