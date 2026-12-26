//! The lines each entry of a JSON workflow is written on, which `serde_json` does not say: Studio
//! opens the file at the step a person clicked.
use blok_lower::Lines;

/// The keys whose array holds entries of a workflow.
const LISTS: [&str; 6] = ["steps", "conditions", "else", "parallel", "onError", "undo"];

/// The lines of every entry of `source`, by its JSON pointer. `source` parsed as JSON before: on a
/// text that is not, the answer is short, never wrong for what it has.
pub fn of(source: &str) -> Lines {
    let mut scan = Scan {
        bytes: source.as_bytes(),
        at: 0,
        line: 1,
        lines: Lines::new(),
    };
    scan.value("", false);
    scan.lines
}

struct Scan<'s> {
    bytes: &'s [u8],
    at: usize,
    line: u32,
    lines: Lines,
}

impl Scan<'_> {
    fn next(&mut self) -> Option<u8> {
        let byte = self.bytes.get(self.at).copied()?;
        self.at += 1;
        self.line += u32::from(byte == b'\n');
        Some(byte)
    }

    /// The next byte that is not space, a comma or a colon, without taking it.
    fn peek(&mut self) -> Option<u8> {
        while let Some(byte) = self.bytes.get(self.at).copied() {
            if !byte.is_ascii_whitespace() && byte != b',' && byte != b':' {
                return Some(byte);
            }
            self.next();
        }
        None
    }

    /// One value at the pointer `path`; an object that is an `entry` leaves its lines.
    fn value(&mut self, path: &str, entry: bool) {
        match self.peek() {
            Some(b'{') => {
                let first = self.line;
                self.next();
                self.object(path);
                if entry {
                    self.lines.insert(path.to_owned(), (first, self.line));
                }
            }
            Some(b'[') => self.array(path, false),
            Some(b'"') => drop(self.text()),
            Some(_) => {
                while let Some(byte) = self.bytes.get(self.at)
                    && !matches!(byte, b',' | b']' | b'}')
                    && !byte.is_ascii_whitespace()
                {
                    self.at += 1;
                }
            }
            None => {}
        }
    }

    fn object(&mut self, path: &str) {
        while self.peek() == Some(b'"') {
            let key = self.text();
            // Inputs are data: a list called "steps" in them holds no entries.
            if key == "inputs" {
                self.value("", false);
                continue;
            }
            let at = format!("{path}/{key}");
            let list = LISTS.contains(&key.as_str()) && self.peek() == Some(b'[');
            if list {
                self.array(&at, true);
            } else {
                self.value(&at, false);
            }
        }
        self.next();
    }

    fn array(&mut self, path: &str, entries: bool) {
        self.next();
        let mut index = 0;
        while let Some(byte) = self.peek() {
            if byte == b']' {
                self.next();
                return;
            }
            let before = self.at;
            self.value(&format!("{path}/{index}"), entries);
            index += 1;
            if self.at == before {
                return;
            }
        }
    }

    /// A string, as written between its quotes.
    fn text(&mut self) -> String {
        self.next();
        let start = self.at;
        while let Some(byte) = self.next() {
            match byte {
                b'\\' => drop(self.next()),
                b'"' => break,
                _ => {}
            }
        }
        let end = self.at.saturating_sub(1).max(start);
        let bytes = self.bytes.get(start..end).unwrap_or_default();
        String::from_utf8_lossy(bytes).into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_entry_has_the_lines_it_is_written_on() {
        let source = r#"{
  "name": "a \"quoted\" { [ name",
  "steps": [
    { "name": "one", "node": "a@1", "inputs": { "steps": [{ "x": -1.5e3 }] } },
    {
      "conditions": [
        { "if": "${one.x} > 1", "steps": [
          { "fail": "no" }
        ] },
        { "else": [{ "wait": { "for": "1d" } }] }
      ]
    },
    { "parallel": [
      { "name": "p", "node": "a@1",
        "undo": [{ "name": "u", "node": "a@1" }] }
    ] }
  ]
}"#;
        assert!(serde_json::from_str::<serde_json::Value>(source).is_ok());
        let expected = [
            ("/steps/0", (4, 4)),
            ("/steps/1", (5, 12)),
            ("/steps/1/conditions/0", (7, 9)),
            ("/steps/1/conditions/0/steps/0", (8, 8)),
            ("/steps/1/conditions/1", (10, 10)),
            ("/steps/1/conditions/1/else/0", (10, 10)),
            ("/steps/2", (13, 16)),
            ("/steps/2/parallel/0", (14, 15)),
            ("/steps/2/parallel/0/undo/0", (15, 15)),
        ];
        let expected: Lines = expected.map(|(at, l)| (at.to_owned(), l)).into();
        assert_eq!(of(source), expected);
    }

    #[test]
    fn a_broken_text_ends_the_scan() {
        for source in [
            "",
            "{",
            "[",
            "{\"steps\": [",
            "{\"steps\": [}",
            "]",
            "\"a",
            "{\"a\"",
        ] {
            of(source);
        }
    }
}
