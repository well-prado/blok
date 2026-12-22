//! `x-amz-checksum-*`: the checksum newer AWS SDKs send with every upload, in a header or in the
//! trailer of an `aws-chunked` body.

use axum::http::HeaderMap;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ring::digest::{Context, SHA256};
use sha1::{Digest as _, Sha1};

use crate::S3Error;

static CRC32C: crc::Crc<u32, crc::Table<16>> =
    crc::Crc::<u32, crc::Table<16>>::new(&crc::CRC_32_ISCSI);
static CRC64: crc::Crc<u64, crc::Table<16>> =
    crc::Crc::<u64, crc::Table<16>>::new(&crc::CRC_64_NVME);

enum State {
    Crc32(crc32fast::Hasher),
    Crc32c(crc::Digest<'static, u32, crc::Table<16>>),
    Crc64(crc::Digest<'static, u64, crc::Table<16>>),
    Sha1(Sha1),
    Sha256(Box<Context>),
}

/// A checksum being computed, with the value the client sent, if it was in the headers.
pub struct Checksum {
    header: &'static str,
    state: State,
    expected: Option<String>,
}

impl std::fmt::Debug for Checksum {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Checksum")
            .field("header", &self.header)
            .field("expected", &self.expected)
            .finish_non_exhaustive()
    }
}

const HEADERS: [&str; 5] = [
    "x-amz-checksum-crc32",
    "x-amz-checksum-crc32c",
    "x-amz-checksum-crc64nvme",
    "x-amz-checksum-sha1",
    "x-amz-checksum-sha256",
];

impl Checksum {
    fn new(header: &'static str, expected: Option<String>) -> Self {
        let state = match header {
            "x-amz-checksum-crc32" => State::Crc32(crc32fast::Hasher::new()),
            "x-amz-checksum-crc32c" => State::Crc32c(CRC32C.digest()),
            "x-amz-checksum-crc64nvme" => State::Crc64(CRC64.digest()),
            "x-amz-checksum-sha1" => State::Sha1(Sha1::new()),
            _ => State::Sha256(Box::new(Context::new(&SHA256))),
        };
        Self {
            header,
            state,
            expected,
        }
    }

    /// The one the request declares, in a header or as its trailer.
    pub fn declared(headers: &HeaderMap) -> Result<Option<Self>, S3Error> {
        let text = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
        for name in HEADERS {
            if let Some(value) = text(name) {
                return Ok(Some(Self::new(name, Some(value.to_owned()))));
            }
        }
        let Some(trailer) = text("x-amz-trailer") else {
            return Ok(None);
        };
        HEADERS
            .iter()
            .find(|name| trailer.trim().eq_ignore_ascii_case(name))
            .map(|name| Some(Self::new(name, None)))
            .ok_or_else(|| S3Error::invalid("The x-amz-trailer header names no known checksum."))
    }

    pub fn update(&mut self, bytes: &[u8]) {
        match &mut self.state {
            State::Crc32(h) => h.update(bytes),
            State::Crc32c(d) => d.update(bytes),
            State::Crc64(d) => d.update(bytes),
            State::Sha1(h) => h.update(bytes),
            State::Sha256(c) => c.update(bytes),
        }
    }

    fn value(self) -> String {
        match self.state {
            State::Crc32(h) => STANDARD.encode(h.finalize().to_be_bytes()),
            State::Crc32c(d) => STANDARD.encode(d.finalize().to_be_bytes()),
            State::Crc64(d) => STANDARD.encode(d.finalize().to_be_bytes()),
            State::Sha1(h) => STANDARD.encode(h.finalize()),
            State::Sha256(c) => STANDARD.encode(c.finish()),
        }
    }

    /// Whether the body has the checksum the client sent, in the headers or in `trailer`.
    pub fn matches(mut self, trailer: Option<&(String, String)>) -> bool {
        let expected = self.expected.take().or_else(|| {
            trailer
                .filter(|(name, _)| name == self.header)
                .map(|(_, value)| value.clone())
        });
        expected.is_some_and(|expected| self.value() == expected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The check values of "123456789" for each algorithm.
    #[test]
    fn known_answers() {
        for (header, expected) in [
            (
                "x-amz-checksum-crc32",
                STANDARD.encode(0xcbf4_3926_u32.to_be_bytes()),
            ),
            (
                "x-amz-checksum-crc32c",
                STANDARD.encode(0xe306_9283_u32.to_be_bytes()),
            ),
            (
                "x-amz-checksum-crc64nvme",
                STANDARD.encode(0xae8b_1486_0a79_9888_u64.to_be_bytes()),
            ),
            (
                "x-amz-checksum-sha1",
                "98O8HYCOBHMq32eZZczDTKeuNEE=".to_owned(),
            ),
            (
                "x-amz-checksum-sha256",
                "FeKw08M4keuw8e9gnsQZQgwg4yDOlMZfvIwzEkSOsiU=".to_owned(),
            ),
        ] {
            let mut sum = Checksum::new(header, Some(expected));
            sum.update(b"1234");
            sum.update(b"56789");
            assert!(sum.matches(None), "{header}");
        }
        assert!(!Checksum::new("x-amz-checksum-crc32", None).matches(None));
    }
}
