//! What a person wrote in a workflow's fields stays here: the model gets a mark in its place, and
//! the mark is changed back in what it answers.

use std::collections::HashMap;

use serde_json::Value;

/// Where a person's values are. The rest is the drawing: names, nodes, conditions, the trigger.
const VALUES: [&str; 5] = ["inputs", "result", "response", "tags", "message"];
/// Where a value stands between quotes, in an expression.
const RULES: [&str; 4] = ["if", "until", "each", "allow"];
/// JSON schemas: the contract of what the workflow takes, whose fields may have any name.
const SCHEMAS: [&str; 4] = ["body", "query", "input", "output"];
const OPEN: &str = "«kept:";
/// A shorter text is a word like any other, in a message of the check.
const SHORTEST_HIDDEN: usize = 4;

/// The values taken out, by the number of their mark.
#[derive(Default)]
pub(super) struct Mask {
    kept: Vec<String>,
    /// Where each is, while they are taken out.
    at: HashMap<String, usize>,
    hidden: Vec<Hidden>,
}

/// A text to hide from a message, among the others from a to z.
struct Hidden {
    text: String,
    /// The number of its mark.
    mark: usize,
    /// The longest of the others that this one starts with.
    within: Option<usize>,
}

impl Mask {
    /// The workflow with a mark for each value nobody `knows` as a name of the project.
    pub(super) fn over(workflow: &Value, knows: &dyn Fn(&str) -> bool) -> (Value, Self) {
        let mut mask = Self::default();
        let mut shown = workflow.clone();
        mask.walk(&mut shown, knows);
        mask.at = HashMap::new();
        mask.hidden = hidden(&mask.kept);
        (shown, mask)
    }

    fn walk(&mut self, value: &mut Value, knows: &dyn Fn(&str) -> bool) {
        match value {
            Value::Array(items) => items.iter_mut().for_each(|one| self.walk(one, knows)),
            Value::Object(fields) => {
                for (key, one) in fields.iter_mut() {
                    match one {
                        _ if SCHEMAS.contains(&key.as_str()) => {}
                        _ if VALUES.contains(&key.as_str()) => self.values(one, knows),
                        Value::String(rule) if RULES.contains(&key.as_str()) => {
                            *rule = self.quoted(rule);
                        }
                        _ => self.walk(one, knows),
                    }
                }
            }
            _ => {}
        }
    }

    fn values(&mut self, value: &mut Value, knows: &dyn Fn(&str) -> bool) {
        match value {
            Value::String(text) if !knows(text) => *text = self.around(text),
            Value::Array(items) => items.iter_mut().for_each(|one| self.values(one, knows)),
            Value::Object(fields) => fields.values_mut().for_each(|one| self.values(one, knows)),
            _ => {}
        }
    }

    /// The text around the `${..}`, which stay.
    fn around(&mut self, text: &str) -> String {
        let (mut out, mut rest) = (String::new(), text);
        while let Some(start) = rest.find("${") {
            let end = closing(&rest[start..]).map_or(rest.len(), |len| start + len);
            out.push_str(&self.mark(&rest[..start]));
            out.push_str(&self.quoted(&rest[start..end]));
            rest = &rest[end..];
        }
        out.push_str(&self.mark(rest));
        out
    }

    /// What stands between quotes in an expression.
    fn quoted(&mut self, text: &str) -> String {
        let (mut out, mut rest) = (String::new(), text);
        while let Some(start) = rest.find(['"', '\'']) {
            let quote = char::from(rest.as_bytes()[start]);
            let inside = &rest[start + 1..];
            out.push_str(&rest[..=start]);
            let Some(len) = inside.find(quote) else {
                out.push_str(&self.mark(inside));
                return out;
            };
            out.push_str(&self.mark(&inside[..len]));
            out.push(quote);
            rest = &inside[len + 1..];
        }
        out.push_str(rest);
        out
    }

    fn mark(&mut self, text: &str) -> String {
        if text.trim().is_empty() {
            return text.to_owned();
        }
        let at = self.at.get(text).copied().unwrap_or_else(|| {
            self.kept.push(text.to_owned());
            self.at.insert(text.to_owned(), self.kept.len() - 1);
            self.kept.len() - 1
        });
        format!("{OPEN}{at}»")
    }

    /// Puts the values back; `Err` is why it could not. A mark is short and its text may be long, so
    /// together they add `most` bytes.
    pub(super) fn restore(&self, value: &mut Value, most: usize) -> Result<(), String> {
        let mut room = most;
        self.put_back(value, &mut room)
    }

    fn put_back(&self, value: &mut Value, room: &mut usize) -> Result<(), String> {
        match value {
            Value::String(text) if text.contains(OPEN) => {
                *text = self.whole(text, room)?;
                Ok(())
            }
            Value::Array(items) => items
                .iter_mut()
                .try_for_each(|one| self.put_back(one, room)),
            Value::Object(fields) => {
                let mut fields = fields.values_mut();
                fields.try_for_each(|one| self.put_back(one, room))
            }
            _ => Ok(()),
        }
    }

    fn whole(&self, text: &str, room: &mut usize) -> Result<String, String> {
        let mut parts = text.split(OPEN);
        let mut out = parts.next().unwrap_or_default().to_owned();
        for part in parts {
            let (number, rest) = part.split_once('»').unwrap_or((part, ""));
            let kept = number.parse::<usize>().ok();
            let kept = kept.and_then(|at| self.kept.get(at)).ok_or_else(|| {
                let number: String = number.chars().take(20).collect();
                format!("There is no {OPEN}{number}». Write the text itself.")
            })?;
            let left = room.checked_sub(kept.len());
            *room = left.ok_or("The marks repeat too much text. Use each one less.")?;
            out.push_str(kept);
            out.push_str(rest);
        }
        Ok(out)
    }

    /// A message about the whole workflow, with the marks again. It goes over the message once and
    /// never over a mark it wrote: a value may look like one (BLOK-720).
    pub(super) fn hide(&self, message: &str) -> String {
        let (mut out, mut covered) = (String::new(), 0);
        for (at, c) in message.char_indices() {
            // A value may begin inside another, and end after it.
            if let Some(found) = self.starting(&message[at..])
                && at + found.text.len() > covered
            {
                covered = at + found.text.len();
                out.push_str(OPEN);
                out.push_str(&found.mark.to_string());
                out.push('»');
            } else if at >= covered {
                out.push(c);
            }
        }
        out
    }

    /// The longest text to hide that `rest` starts with. Whatever `rest` starts with is also the start
    /// of the last one that is not after it, so only that one and those within it are looked at.
    fn starting(&self, rest: &str) -> Option<&Hidden> {
        let after = self.hidden.partition_point(|one| one.text.as_str() <= rest);
        let mut one = self.hidden.get(after.checked_sub(1)?)?;
        let same = one.text.bytes().zip(rest.bytes());
        let same = same.take_while(|(a, b)| a == b).count();
        while one.text.len() > same {
            one = self.hidden.get(one.within?)?;
        }
        Some(one)
    }
}

/// The `kept` texts that are not a word like any other, also as JSON writes them.
fn hidden(kept: &[String]) -> Vec<Hidden> {
    let long = kept.iter().enumerate();
    let long = long.filter(|(_, text)| text.chars().count() >= SHORTEST_HIDDEN);
    let mut all: Vec<(String, usize)> = Vec::new();
    for (mark, text) in long {
        let written = Value::from(text.as_str()).to_string();
        let written = &written[1..written.len() - 1];
        if written != text {
            all.push((written.to_owned(), mark));
        }
        all.push((text.clone(), mark));
    }
    all.sort_unstable();
    all.dedup_by(|a, b| a.0 == b.0);
    let mut hidden: Vec<Hidden> = Vec::with_capacity(all.len());
    for (text, mark) in all {
        let mut within = hidden.len().checked_sub(1);
        while let Some(at) = within
            && !text.starts_with(&hidden[at].text)
        {
            within = hidden[at].within;
        }
        hidden.push(Hidden { text, mark, within });
    }
    hidden
}

/// How long the `${..}` that `text` starts with is.
fn closing(text: &str) -> Option<usize> {
    let mut depth = 0_usize;
    text.char_indices().find_map(|(at, c)| {
        match c {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            _ => return None,
        }
        (depth == 0).then_some(at + c.len_utf8())
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn no_value_leaves_and_each_comes_back() {
        let workflow = json!({
            "name": "orders/tell",
            "trigger": { "http": { "method": "POST", "path": "/orders",
                "body": { "properties": { "message": { "type": "string" } } } } },
            "steps": [
                { "name": "read", "node": "db/query@1",
                  "inputs": { "query": "orders/one", "params": { "id": "${request.body.id}" } } },
                { "name": "tell", "node": "slack/send-message@1",
                  "if": "${read.rows.0.email} == \"ana@shop.example\"",
                  "inputs": { "text": "Olá ${read.rows.0['nome dela']}, pix 123.456", "times": 3 } },
                { "fail": "not_found", "message": "Ligue 11 99999" }
            ],
            "result": { "token": "sk_live_1" }
        });
        let (shown, mask) = Mask::over(&workflow, &|text| text == "orders/one");
        let text = shown.to_string();
        for secret in ["ana@", "Olá", "nome dela", "123.456", "99999", "sk_live_1"] {
            assert!(!text.contains(secret), "{secret} left: {text}");
        }
        for name in [
            "orders/one",
            "${request.body.id}",
            "slack/send-message@1",
            "/orders",
            "string",
        ] {
            assert!(text.contains(name), "{name} is gone: {text}");
        }
        let mut back = shown;
        mask.restore(&mut back, 1_000).unwrap();
        assert_eq!(back, workflow);
    }

    #[test]
    fn a_mark_that_was_not_given_is_told_and_messages_are_hidden() {
        let (_, mask) = Mask::over(&json!({ "result": "a \"b\" secret" }), &|_| false);
        let mut made = json!({ "x": "«kept:7»" });
        let why = mask.restore(&mut made, 1_000).unwrap_err();
        assert!(why.contains("«kept:7»"), "{why}");
        let mut many = json!(vec!["«kept:0»"; 100]);
        let why = mask.restore(&mut many, 1_000).unwrap_err();
        assert!(why.contains("too much"), "{why}");
        let hidden = mask.hide(r#"value "a \"b\" secret" is not one"#);
        assert_eq!(hidden, "value \"«kept:0»\" is not one");
    }

    #[test]
    fn values_that_look_like_marks_cost_little() {
        let values: Vec<String> = (0..2_000).map(|at| format!("kept:{at}")).collect();
        let (_, mask) = Mask::over(&json!({ "result": values }), &|_| false);
        let message = "«kept:7» ".repeat(1_600);
        let start = std::time::Instant::now();
        let hidden = mask.hide(&message);
        assert!(hidden.len() < 4 * message.len(), "{}", hidden.len());
        assert!(start.elapsed().as_secs() < 2, "{:?}", start.elapsed());
        assert!(hidden.starts_with("««kept:7»» "));
        // Each begins the next one, which is the worst there is to look for.
        let nested: Vec<String> = (4..1_500).map(|len| "a".repeat(len)).collect();
        let (_, mask) = Mask::over(&json!({ "result": nested }), &|_| false);
        let start = std::time::Instant::now();
        let hidden = mask.hide(&"a".repeat(16_000));
        assert!(!hidden.contains("aaaa"));
        assert!(start.elapsed().as_secs() < 10, "{:?}", start.elapsed());
    }

    #[test]
    fn the_longest_is_hidden_and_what_overlaps_too() {
        let values = json!({ "result": ["abcd", "abcd-1", "abcz", "-1-secret"] });
        let (_, mask) = Mask::over(&values, &|_| false);
        assert_eq!(mask.hide("é abcd, abcd-1."), "é «kept:0», «kept:1».");
        assert_eq!(mask.hide("abcd-1-secret!"), "«kept:1»«kept:3»!");
        assert_eq!(mask.hide("abc"), "abc");
    }
}
