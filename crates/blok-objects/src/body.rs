//! An object's bytes on their way in: cut into blocks, hashed, and checked against what the
//! client said it sent.

use std::collections::VecDeque;

use axum::body::BodyDataStream;
use bytes::{Buf as _, Bytes, BytesMut};
use futures::StreamExt as _;
use md5::{Digest as _, Md5};
use ring::digest::{Context, SHA256};

use crate::S3Error;
use crate::blob::{BLOCK, Block, hex};
use crate::buffers::Buffer;
use crate::checksum::Checksum;
use crate::chunked::ChunkedDecoder;
use crate::cluster::{Cluster, Written};

/// Bodies up to this many bytes are hashed on the spot; above it, on the blocking threads.
const INLINE: usize = 64 << 10;

/// Bodies up to this many bytes get a buffer of their own size instead of a block's.
const SMALL: usize = 256 << 10;

/// Cuts a stream of pieces into blocks of [`BLOCK`] bytes.
#[derive(Debug)]
pub struct Blocks {
    /// Received and not in a block yet.
    waiting: VecDeque<Bytes>,
    block: Option<Buffer>,
    small: bool,
}

impl Blocks {
    /// `expected`: how many bytes will come, when known.
    pub fn new(expected: Option<u64>) -> Self {
        Self {
            waiting: VecDeque::new(),
            block: None,
            small: expected.is_some_and(|n| n <= SMALL as u64),
        }
    }

    pub fn push(&mut self, bytes: Bytes) {
        if !bytes.is_empty() {
            self.waiting.push_back(bytes);
        }
    }

    /// The next whole block.
    pub fn pop(&mut self) -> Option<Bytes> {
        if self.small {
            return None;
        }
        while let Some(piece) = self.waiting.front_mut() {
            let block = self.block.get_or_insert_with(Buffer::take);
            let taken = block.fill(piece);
            piece.advance(taken);
            if piece.is_empty() {
                self.waiting.pop_front();
            }
            if block.len() == BLOCK {
                return self.block.take().map(Buffer::freeze);
            }
        }
        None
    }

    /// What is left at the end.
    pub fn last(&mut self) -> Option<Bytes> {
        if !self.small {
            return self.block.take().map(Buffer::freeze);
        }
        // Mostly one piece: it is the block.
        let first = self.waiting.pop_front()?;
        if self.waiting.is_empty() {
            return Some(first);
        }
        let mut all = BytesMut::from(first);
        for piece in self.waiting.drain(..) {
            all.extend_from_slice(&piece);
        }
        Some(all.freeze())
    }
}

/// What the client said of the body, checked when it ended.
#[derive(Debug, Default)]
pub struct Claims {
    /// Decoded length (`Content-Length`, or `x-amz-decoded-content-length`).
    pub length: Option<u64>,
    /// `x-amz-content-sha256`, when it is a hash.
    pub sha256: Option<String>,
    /// `Content-MD5`, decoded.
    pub md5: Option<Vec<u8>>,
    /// `x-amz-checksum-*`, from the headers or named by `x-amz-trailer`.
    pub checksum: Option<Checksum>,
}

/// A request's body, out of its `aws-chunked` framing.
#[derive(Debug)]
pub struct Incoming {
    stream: BodyDataStream,
    chunked: Option<ChunkedDecoder>,
    blocks: Blocks,
    claims: Claims,
    received: u64,
    ended: bool,
}

fn broken(why: impl std::fmt::Display) -> S3Error {
    S3Error::new(
        400,
        "IncompleteBody",
        format!("The request body broke off: {why}"),
    )
}

impl Incoming {
    pub fn new(body: axum::body::Body, chunked: Option<ChunkedDecoder>, claims: Claims) -> Self {
        Self {
            stream: body.into_data_stream(),
            chunked,
            blocks: Blocks::new(claims.length),
            claims,
            received: 0,
            ended: false,
        }
    }

    /// The next block, shorter only when it is the last.
    async fn next(&mut self) -> Result<Option<Bytes>, S3Error> {
        loop {
            if let Some(block) = self.blocks.pop() {
                return Ok(Some(block));
            }
            if self.ended {
                return Ok(self.blocks.last());
            }
            let Some(piece) = self.stream.next().await else {
                self.ended = true;
                if let Some(chunked) = &mut self.chunked {
                    chunked.finish()?;
                }
                continue;
            };
            let piece = piece.map_err(broken)?;
            match &mut self.chunked {
                None => self.take(piece)?,
                Some(chunked) => {
                    for data in chunked.push(&piece)? {
                        self.take(data)?;
                    }
                }
            }
        }
    }

    fn take(&mut self, piece: Bytes) -> Result<(), S3Error> {
        self.received += piece.len() as u64;
        if self.claims.length.is_some_and(|n| self.received > n) {
            return Err(broken("more bytes than declared"));
        }
        self.blocks.push(piece);
        Ok(())
    }

    /// The whole body, for the XML of a control request.
    pub async fn read_all(mut self, limit: usize) -> Result<Bytes, S3Error> {
        let mut all = BytesMut::new();
        let mut hashes = Hashes::new(&mut self.claims);
        while let Some(block) = self.next().await? {
            if all.len() + block.len() > limit {
                return Err(S3Error::new(
                    400,
                    "MalformedXML",
                    "The request body is too large.",
                ));
            }
            all.extend_from_slice(&block);
            let block = Block::new(block);
            hashes.update(&block);
        }
        self.check(hashes)?;
        Ok(all.freeze())
    }

    /// Writes the body to the replicas. The answer is `None` for an empty body, which needs no
    /// blob, and the MD5. Nothing readable is left when it fails.
    pub async fn store(
        mut self,
        cluster: &Cluster,
    ) -> Result<(Option<Written>, [u8; 16]), S3Error> {
        let mut hashes = Hashes::new(&mut self.claims);
        let mut writer = None;
        while let Some(bytes) = self.next().await? {
            let block;
            (hashes, block) = hashes.block(bytes).await?;
            writer
                .get_or_insert_with(|| cluster.write())
                .write(block)
                .await?;
        }
        let md5 = self.check(hashes)?;
        let written = match writer {
            Some(writer) => Some(writer.finish().await?),
            None => None,
        };
        Ok((written, md5))
    }

    /// Holds the hashes against the claims; answers the MD5.
    fn check(&mut self, hashes: Hashes) -> Result<[u8; 16], S3Error> {
        if self.claims.length.is_some_and(|n| n != self.received) {
            return Err(broken("fewer bytes than declared"));
        }
        let trailer = self.chunked.as_mut().and_then(ChunkedDecoder::trailer);
        let (md5, sha256, checksum) = hashes.finish();
        if let Some(expected) = &self.claims.sha256
            && !sha256.is_some_and(|got| got.eq_ignore_ascii_case(expected))
        {
            return Err(S3Error::new(
                400,
                "XAmzContentSHA256Mismatch",
                "The provided 'x-amz-content-sha256' header does not match what was computed.",
            ));
        }
        let bad = || {
            S3Error::new(
                400,
                "BadDigest",
                "The checksum you specified did not match what was received.",
            )
        };
        if self.claims.md5.as_ref().is_some_and(|m| m[..] != md5[..]) {
            return Err(bad());
        }
        if let Some(checksum) = checksum
            && !checksum.matches(trailer.as_ref())
        {
            return Err(bad());
        }
        Ok(md5)
    }
}

/// Hashes over the whole body, besides the digest of each block.
#[derive(Debug)]
struct Hashes {
    md5: Md5,
    /// Only when the client sent the hash of its body.
    sha256: Option<Sha>,
    checksum: Option<Checksum>,
}

/// The body's SHA-256: that of its only block, which is known, until a second one comes.
enum Sha {
    Empty,
    One(Block),
    Many(Box<Context>),
}

impl std::fmt::Debug for Sha {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Sha({self})")
    }
}

impl std::fmt::Display for Sha {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let raw = match self {
            Self::Empty => crate::blob::sha256(b"").to_vec(),
            Self::One(block) => block.digest.to_vec(),
            Self::Many(ctx) => ctx.as_ref().clone().finish().as_ref().to_vec(),
        };
        f.write_str(&hex(&raw))
    }
}

impl Hashes {
    fn new(claims: &mut Claims) -> Self {
        Self {
            md5: Md5::new(),
            sha256: claims.sha256.is_some().then_some(Sha::Empty),
            checksum: claims.checksum.take(),
        }
    }

    fn update(&mut self, block: &Block) {
        self.md5.update(&block.bytes);
        self.update_rest(block);
    }

    fn update_rest(&mut self, block: &Block) {
        if let Some(checksum) = &mut self.checksum {
            checksum.update(&block.bytes);
        }
        let Some(sha) = self.sha256.take() else {
            return;
        };
        self.sha256 = Some(match sha {
            Sha::Empty => Sha::One(block.clone()),
            Sha::One(first) => {
                let mut ctx = Context::new(&SHA256);
                ctx.update(&first.bytes);
                ctx.update(&block.bytes);
                Sha::Many(Box::new(ctx))
            }
            Sha::Many(mut ctx) => {
                ctx.update(&block.bytes);
                Sha::Many(ctx)
            }
        });
    }

    /// Hashes the next block; the MD5, the slowest, beside the others.
    async fn block(mut self, bytes: Bytes) -> Result<(Self, Block), S3Error> {
        if bytes.len() <= INLINE {
            let block = Block::new(bytes);
            self.update(&block);
            return Ok((self, block));
        }
        let mut md5 = std::mem::take(&mut self.md5);
        let copy = bytes.clone();
        let (md5, rest) = tokio::join!(
            tokio::task::spawn_blocking(move || {
                md5.update(&copy);
                md5
            }),
            tokio::task::spawn_blocking(move || {
                let block = Block::new(bytes);
                self.update_rest(&block);
                (self, block)
            })
        );
        let failed = |e: tokio::task::JoinError| S3Error::from(crate::StoreError::from(e));
        let (mut this, block) = rest.map_err(failed)?;
        this.md5 = md5.map_err(failed)?;
        Ok((this, block))
    }

    fn finish(self) -> ([u8; 16], Option<String>, Option<Checksum>) {
        (
            self.md5.finalize().into(),
            self.sha256.map(|sha| sha.to_string()),
            self.checksum,
        )
    }
}

/// Reads up to a line end from `buffer`: the line without it, once it is all there.
pub(crate) fn take_line(buffer: &mut BytesMut) -> Option<Bytes> {
    let end = buffer.windows(2).position(|w| w == b"\r\n")?;
    let line = buffer.split_to(end).freeze();
    buffer.advance(2);
    Some(line)
}
