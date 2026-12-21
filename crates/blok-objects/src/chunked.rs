//! `aws-chunked` bodies: chunks that each carry a signature chained to the one before, and an
//! optional trailer with a checksum.

use bytes::{Buf as _, Bytes, BytesMut};
use ring::digest::{Context, SHA256};
use ring::hmac;

use crate::S3Error;
use crate::blob::{hex, sha256};
use crate::body::take_line;

/// The longest line of framing.
const LINE: usize = 8 << 10;

/// What signs the chunks, from the request's own signature.
#[derive(Clone)]
pub struct ChunkSigner {
    pub key: hmac::Key,
    /// `20130524T000000Z`.
    pub date: String,
    /// `20130524/us-east-1/s3/aws4_request`.
    pub scope: String,
    /// The signature of the request, then of each chunk.
    pub previous: String,
}

impl std::fmt::Debug for ChunkSigner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChunkSigner")
            .field("scope", &self.scope)
            .finish_non_exhaustive()
    }
}

impl ChunkSigner {
    /// Checks the signature `sent` for the chunk or trailer with hash `hash`.
    fn verify(&mut self, trailer: bool, hash: &str, sent: &str) -> Result<(), S3Error> {
        let (kind, empty) = if trailer {
            ("AWS4-HMAC-SHA256-TRAILER", String::new())
        } else {
            (
                "AWS4-HMAC-SHA256-PAYLOAD",
                format!("{}\n", hex(&sha256(b""))),
            )
        };
        let text = format!(
            "{kind}\n{}\n{}\n{}\n{empty}{hash}",
            self.date, self.scope, self.previous
        );
        let expected = hex(hmac::sign(&self.key, text.as_bytes()).as_ref());
        if !crate::sigv4::same(&expected, sent) {
            return Err(crate::sigv4::mismatch());
        }
        self.previous = expected;
        Ok(())
    }
}

enum Step {
    /// Before `<hex size>[;chunk-signature=..]`.
    Head,
    /// In a chunk: bytes left, the signature it came with, its hash so far.
    Data(usize, String, Option<Box<Context>>),
    /// Before the line end that follows a chunk's bytes.
    DataEnd,
    /// After the last chunk.
    Trailer,
    Done,
}

/// Takes the framing off a body, checking each chunk's signature.
pub struct ChunkedDecoder {
    signer: Option<ChunkSigner>,
    step: Step,
    buffer: BytesMut,
    has_trailer: bool,
    /// `name:value\n` of the trailer, as it is signed.
    signed: String,
    trailer: Option<(String, String)>,
}

impl std::fmt::Debug for ChunkedDecoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChunkedDecoder")
            .field("signed", &self.signer.is_some())
            .field("trailer", &self.trailer)
            .finish_non_exhaustive()
    }
}

fn malformed() -> S3Error {
    S3Error::new(
        400,
        "InvalidRequest",
        "The aws-chunked body is not well formed.",
    )
}

impl ChunkedDecoder {
    /// `signer`: `None` when the chunks are not signed. `has_trailer`: the request announced one.
    pub fn new(signer: Option<ChunkSigner>, has_trailer: bool) -> Self {
        Self {
            signer,
            step: Step::Head,
            buffer: BytesMut::new(),
            has_trailer,
            signed: String::new(),
            trailer: None,
        }
    }

    /// The checksum the trailer held.
    pub fn trailer(&mut self) -> Option<(String, String)> {
        self.trailer.take()
    }

    /// Takes the next piece of the body and answers the object bytes in it.
    pub fn push(&mut self, piece: Bytes) -> Result<Vec<Bytes>, S3Error> {
        self.buffer.extend_from_slice(&piece);
        let mut out = Vec::new();
        while self.advance(&mut out)? {}
        Ok(out)
    }

    /// The body ended: it must have ended where the framing does.
    pub fn finish(&mut self) -> Result<(), S3Error> {
        // Some clients leave out the last empty line.
        if matches!(self.step, Step::Trailer) && !self.has_trailer && self.buffer.is_empty() {
            self.step = Step::Done;
        }
        if matches!(self.step, Step::Done) && self.buffer.is_empty() {
            Ok(())
        } else {
            Err(S3Error::new(
                400,
                "IncompleteBody",
                "The aws-chunked body broke off.",
            ))
        }
    }

    /// One step; `false` when it needs more bytes.
    fn advance(&mut self, out: &mut Vec<Bytes>) -> Result<bool, S3Error> {
        match std::mem::replace(&mut self.step, Step::Done) {
            Step::Head => {
                let Some(line) = self.line()? else {
                    self.step = Step::Head;
                    return Ok(false);
                };
                self.head(&line)?;
                Ok(true)
            }
            Step::Data(left, signature, mut hash) => {
                if self.buffer.is_empty() {
                    self.step = Step::Data(left, signature, hash);
                    return Ok(false);
                }
                let bytes = self.buffer.split_to(left.min(self.buffer.len())).freeze();
                if let Some(hash) = &mut hash {
                    hash.update(&bytes);
                }
                let left = left - bytes.len();
                out.push(bytes);
                self.step = if left > 0 {
                    Step::Data(left, signature, hash)
                } else {
                    if let (Some(signer), Some(hash)) = (&mut self.signer, hash) {
                        signer.verify(false, &hex(hash.finish().as_ref()), &signature)?;
                    }
                    Step::DataEnd
                };
                Ok(true)
            }
            Step::DataEnd => {
                if self.buffer.len() < 2 {
                    self.step = Step::DataEnd;
                    return Ok(false);
                }
                if &self.buffer[..2] != b"\r\n" {
                    return Err(malformed());
                }
                self.buffer.advance(2);
                self.step = Step::Head;
                Ok(true)
            }
            Step::Trailer => {
                let Some(line) = self.line()? else {
                    self.step = Step::Trailer;
                    return Ok(false);
                };
                self.trailer_line(&line)?;
                Ok(true)
            }
            Step::Done => {
                // Only line ends may follow.
                if self.buffer.iter().any(|b| !matches!(b, b'\r' | b'\n')) {
                    return Err(malformed());
                }
                self.buffer.clear();
                Ok(false)
            }
        }
    }

    fn line(&mut self) -> Result<Option<Bytes>, S3Error> {
        let line = take_line(&mut self.buffer);
        if line.is_none() && self.buffer.len() > LINE {
            return Err(malformed());
        }
        Ok(line)
    }

    fn head(&mut self, line: &[u8]) -> Result<(), S3Error> {
        let line = std::str::from_utf8(line).map_err(|_| malformed())?;
        let (size, rest) = line.split_once(';').unwrap_or((line, ""));
        let size = usize::from_str_radix(size.trim(), 16).map_err(|_| malformed())?;
        let signature = rest
            .trim()
            .strip_prefix("chunk-signature=")
            .unwrap_or_default()
            .to_owned();
        if size > 0 {
            let hash = self
                .signer
                .is_some()
                .then(|| Box::new(Context::new(&SHA256)));
            self.step = Step::Data(size, signature, hash);
            return Ok(());
        }
        if let Some(signer) = &mut self.signer {
            signer.verify(false, &hex(&sha256(b"")), &signature)?;
        }
        self.step = Step::Trailer;
        Ok(())
    }

    fn trailer_line(&mut self, line: &[u8]) -> Result<(), S3Error> {
        let line = std::str::from_utf8(line).map_err(|_| malformed())?;
        if line.is_empty() {
            // The end. A signed trailer that never came with its signature is refused.
            if self.has_trailer && (self.trailer.is_none() || !self.signed.is_empty()) {
                return Err(malformed());
            }
            self.step = Step::Done;
            return Ok(());
        }
        let (name, value) = line.split_once(':').ok_or_else(malformed)?;
        let (name, value) = (name.trim().to_ascii_lowercase(), value.trim());
        self.step = Step::Trailer;
        if name == "x-amz-trailer-signature" {
            let hash = hex(&sha256(self.signed.as_bytes()));
            if let Some(signer) = &mut self.signer {
                signer.verify(true, &hash, value)?;
            }
            self.signed.clear();
            // The signature is the last line, with or without an empty one after it.
            self.step = Step::Done;
            return Ok(());
        }
        if self.trailer.is_some() || !self.has_trailer {
            return Err(malformed());
        }
        if self.signer.is_some() {
            self.signed = format!("{name}:{value}\n");
        }
        self.trailer = Some((name, value.to_owned()));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The example of the S3 documentation, "Example Calculations" of chunked uploads.
    fn example() -> (ChunkSigner, Vec<u8>) {
        let key = crate::sigv4::signing_key(
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            "20130524",
            "us-east-1",
        );
        let signer = ChunkSigner {
            key,
            date: "20130524T000000Z".into(),
            scope: "20130524/us-east-1/s3/aws4_request".into(),
            previous: "4f232c4386841ef735655705268965c44a0e4690baa4adea153f7db9fa80a0a9".into(),
        };
        let mut raw = Vec::new();
        raw.extend_from_slice(b"10000;chunk-signature=ad80c730a21e5b8d04586a2213dd63b9a0e99e0e2307b0ade35a65485a288648\r\n");
        raw.extend_from_slice(&vec![b'a'; 65536]);
        raw.extend_from_slice(b"\r\n400;chunk-signature=0055627c9e194cb4542bae2aa5492e3c1575bbb81b612b7d234b86a503ef5497\r\n");
        raw.extend_from_slice(&vec![b'a'; 1024]);
        raw.extend_from_slice(b"\r\n0;chunk-signature=b6c6ea8a5354eaf15b3cb7646744f4275b71ea724fed81ceb9323e279d449df9\r\n\r\n");
        (signer, raw)
    }

    #[test]
    fn the_documented_example_in_pieces_of_any_size() {
        for size in [1, 7, 100, 70_000] {
            let (signer, raw) = example();
            let mut decoder = ChunkedDecoder::new(Some(signer), false);
            let mut got = 0;
            for piece in raw.chunks(size) {
                for data in decoder.push(Bytes::copy_from_slice(piece)).unwrap() {
                    assert!(data.iter().all(|b| *b == b'a'));
                    got += data.len();
                }
            }
            decoder.finish().unwrap();
            assert_eq!(got, 66_560);
        }
    }

    #[test]
    fn a_changed_byte_and_a_cut_body_are_refused() {
        let (signer, mut raw) = example();
        raw[5000] = b'b';
        let mut decoder = ChunkedDecoder::new(Some(signer), false);
        let err = decoder.push(raw.into()).unwrap_err();
        assert_eq!(err.code, "SignatureDoesNotMatch");

        let (signer, raw) = example();
        let mut decoder = ChunkedDecoder::new(Some(signer), false);
        decoder
            .push(Bytes::copy_from_slice(&raw[..66_000]))
            .unwrap();
        assert_eq!(decoder.finish().unwrap_err().code, "IncompleteBody");
    }

    #[test]
    fn an_unsigned_body_with_a_trailer() {
        let mut decoder = ChunkedDecoder::new(None, true);
        let raw = b"5\r\nhello\r\n0\r\nx-amz-checksum-crc32:NhCmhg==\r\n\r\n";
        assert_eq!(decoder.push(Bytes::from_static(raw)).unwrap(), ["hello"]);
        decoder.finish().unwrap();
        let expected = ("x-amz-checksum-crc32".to_owned(), "NhCmhg==".to_owned());
        assert_eq!(decoder.trailer(), Some(expected));

        // Announced and missing.
        let mut decoder = ChunkedDecoder::new(None, true);
        assert!(decoder.push(Bytes::from_static(b"0\r\n\r\n")).is_err());
    }
}
