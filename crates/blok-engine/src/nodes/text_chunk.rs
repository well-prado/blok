//! `text/chunk@1`: a long text cut into chunks of at most `maxTokens` tokens, each starting with
//! the last `overlap` tokens of the one before (for embeddings and retrieval, RAG). Tokens are
//! estimated, not counted by a model's tokenizer: a word of `n` characters counts `ceil(n / 4)`
//! (at least 1), close to what GPT and Claude tokenizers give for English and Portuguese prose.
//! A chunk ends at a paragraph break, else at a sentence end, when one falls in its second half;
//! a word longer than a whole chunk is cut. `start` and `end` count characters (Unicode scalar
//! values) of the input; a chunk's `text` is the input between them, its spacing kept.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, int, node, text};

pub const ID: &str = "text/chunk@1";

/// The most chunks one call gives.
const MAX_CHUNKS: usize = 10_000;

/// Input `{text, maxTokens?, overlap?}`; output `{chunks: [{index, text, start, end, tokens}], count}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Splits a long text into overlapping chunks of about maxTokens tokens, on paragraph or sentence breaks (RAG).",
            "input": { "type": "object", "additionalProperties": false, "required": ["text"],
                "properties": {
                    "text": { "type": "string", "maxLength": 10_000_000 },
                    "maxTokens": { "type": "integer", "minimum": 1, "maximum": 100_000, "default": 500 },
                    "overlap": { "type": "integer", "minimum": 0, "default": 50 }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["chunks", "count"],
                "properties": {
                    "count": { "type": "integer" },
                    "chunks": { "type": "array", "items": { "type": "object", "additionalProperties": false,
                        "required": ["index", "text", "start", "end", "tokens"],
                        "properties": {
                            "index": { "type": "integer" },
                            "text": { "type": "string" },
                            "start": { "type": "integer" },
                            "end": { "type": "integer" },
                            "tokens": { "type": "integer", "description": "Estimated." }
                        } } }
                } },
            "errors": ["invalid_input", "too_large"],
            "errorMeanings": {
                "invalid_input": "overlap is not smaller than maxTokens.",
                "too_large": "The text makes more than 10,000 chunks; raise maxTokens or split it first."
            }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

/// A word of the input: its byte range, its character range and its estimated tokens.
#[derive(Clone, Copy)]
struct Word {
    start: usize,
    end: usize,
    cstart: usize,
    cend: usize,
    tokens: usize,
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let text = text(input, "text");
    let max = usize::try_from(int(input, "maxTokens", 500))
        .unwrap_or(500)
        .max(1);
    let overlap = usize::try_from(int(input, "overlap", 50)).unwrap_or(0);
    if overlap >= max {
        return Err(call.fail("invalid_input", "overlap must be smaller than maxTokens."));
    }
    let words = words(text, max);
    let mut chunks = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let j = chunk_end(text, &words, i, max);
        if chunks.len() == MAX_CHUNKS {
            return Err(call.fail("too_large", "The text makes more than 10,000 chunks."));
        }
        let (first, last) = (words[i], words[j - 1]);
        chunks.push(json!({
            "index": chunks.len(),
            "text": &text[first.start..last.end],
            "start": first.cstart,
            "end": last.cend,
            "tokens": words[i..j].iter().map(|w| w.tokens).sum::<usize>(),
        }));
        if j == words.len() {
            break;
        }
        let mut next = j;
        let mut kept = 0;
        while next > i + 1 && kept + words[next - 1].tokens <= overlap {
            next -= 1;
            kept += words[next].tokens;
        }
        i = next;
    }
    Ok(json!({ "count": chunks.len(), "chunks": chunks }))
}

/// Where the chunk that starts at word `i` ends (exclusive): as many words as fit in `max`
/// tokens, moved back to a paragraph break, else a sentence end, in the chunk's second half.
fn chunk_end(text: &str, words: &[Word], i: usize, max: usize) -> usize {
    let mut j = i;
    let mut sum = 0;
    while j < words.len() && (j == i || sum + words[j].tokens <= max) {
        sum += words[j].tokens;
        j += 1;
    }
    if j == words.len() {
        return j;
    }
    let half = i + (j - i).div_ceil(2);
    let gap = |k: usize| &text[words[k - 1].end..words[k].start];
    let paragraph = (half..=j)
        .rev()
        .find(|&k| k > i && gap(k).matches('\n').count() >= 2);
    let sentence = || {
        (half..=j).rev().find(|&k| {
            k > i && text[words[k - 1].start..words[k - 1].end].ends_with(['.', '!', '?', '…'])
        })
    };
    paragraph.or_else(sentence).unwrap_or(j)
}

/// The words of `text` (runs without whitespace), a word longer than `max` tokens cut in pieces.
fn words(text: &str, max: usize) -> Vec<Word> {
    let mut out = Vec::new();
    let mut current: Option<Word> = None;
    let piece = max * 4;
    for (ci, (bi, c)) in text.char_indices().enumerate() {
        if c.is_whitespace() {
            if let Some(w) = current.take() {
                out.push(w);
            }
        } else {
            let w = current.get_or_insert(Word {
                start: bi,
                end: bi,
                cstart: ci,
                cend: ci,
                tokens: 0,
            });
            if w.cend - w.cstart == piece {
                out.push(*w);
                *w = Word {
                    start: bi,
                    end: bi,
                    cstart: ci,
                    cend: ci,
                    tokens: 0,
                };
            }
            w.end = bi + c.len_utf8();
            w.cend = ci + 1;
            w.tokens = (w.cend - w.cstart).div_ceil(4);
        }
    }
    out.extend(current);
    out
}
