//! `--live` of `blokctl test` and `blokctl prove` (BLOK-445): one line of JSON on stdout for each
//! thing that ends, as it ends, so Studio and agents follow a run instead of waiting for it. The
//! last line, `end`, holds the report `--json` prints.

use std::io::Write as _;

use blok_domain::BlokError;
use serde_json::{Value, json};

/// Tells nothing unless it is on.
#[derive(Debug, Clone, Copy, Default)]
pub struct Live(bool);

impl Live {
    #[must_use]
    pub const fn new(on: bool) -> Self {
        Self(on)
    }

    pub(crate) const fn is_on(self) -> bool {
        self.0
    }

    /// One line: `facts` with `"event": <event>`.
    pub(crate) fn tell(self, event: &str, mut facts: Value) {
        if !self.0 {
            return;
        }
        facts["event"] = json!(event);
        let mut out = std::io::stdout().lock();
        // Nobody reads any more: the run still has its exit code.
        let _unread = writeln!(out, "{facts}").and_then(|()| out.flush());
    }

    /// The last line, from what the command would answer with `--json`; the command itself then
    /// has nothing more to print.
    pub(crate) fn end(self, answer: Result<String, BlokError>) -> Result<String, BlokError> {
        if !self.0 {
            return answer;
        }
        match answer {
            Ok(text) => {
                let report: Value = serde_json::from_str(&text).unwrap_or_default();
                self.tell("end", json!({ "ok": true, "report": report }));
                Ok(String::new())
            }
            Err(mut err) => {
                let report = err.extra.as_mut().and_then(|extra| extra.details.take());
                match report {
                    Some(report) => {
                        let facts = json!({ "ok": false, "code": err.code, "report": report });
                        self.tell("end", facts);
                        "The last line has the report.".clone_into(&mut err.message);
                    }
                    None => self.tell(
                        "end",
                        json!({ "ok": false, "code": err.code, "message": err.message }),
                    ),
                }
                Err(err)
            }
        }
    }
}
