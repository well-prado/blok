//! A workflow's `"tags"`: what its runs are about, so a person finds a run by an order or a
//! customer (BLOK-423).

use crate::expr::{TemplatePart, parse_template};
use crate::ir::Workflow;

/// The most tags a workflow gives its runs.
pub const MAX_TAGS: usize = 8;
/// The longest name of a tag.
const NAME_MAX: usize = 40;
/// What a tag may read: a run gets its tags when it starts, before any step.
const ROOTS: [&str; 3] = ["request", "auth", "env"];

fn is_name(name: &str) -> bool {
    let letter = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    name.len() <= NAME_MAX
        && name.starts_with(|c: char| c.is_ascii_alphabetic())
        && name.chars().all(letter)
}

pub(crate) fn check(workflow: &Workflow, problems: &mut Vec<String>) {
    let tags = &workflow.tags;
    if tags.len() > MAX_TAGS {
        problems.push(format!(
            "It has {} tags, and a run takes at most {MAX_TAGS}.",
            tags.len()
        ));
    }
    for (name, template) in tags {
        if !is_name(name) {
            problems.push(format!(
                "tags.{name}: a tag's name starts with a letter and has only letters, digits, \"_\" and \"-\", at most {NAME_MAX}."
            ));
        }
        let parts = match parse_template(template) {
            Ok(parts) => parts,
            Err(why) => {
                problems.push(format!("tags.{name}: {why}"));
                continue;
            }
        };
        for part in &parts {
            let TemplatePart::Path(path) = part else {
                continue;
            };
            if !path
                .first()
                .is_some_and(|root| ROOTS.contains(&root.as_str()))
            {
                problems.push(format!(
                    "tags.{name} reads \"${{{}}}\". A run gets its tags when it starts, so they read only request, auth and env.",
                    path.join(".")
                ));
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn problems(tags: &Value) -> Vec<String> {
        let workflow = json!({ "name": "pay", "steps": [], "tags": tags });
        let mut found = Vec::new();
        check(&serde_json::from_value(workflow).unwrap(), &mut found);
        found
    }

    #[test]
    fn tags_read_only_what_a_run_has_when_it_starts() {
        let good = json!({ "order": "${request.body.orderId}", "by": "u-${auth.subject}", "zone": "${env.BLOK_PUBLIC_ZONE}", "kind": "pix" });
        assert_eq!(problems(&good), Vec::<String>::new());
        let step = problems(&json!({ "order": "${order.id}" }));
        assert!(step[0].contains("${order.id}"), "{step:?}");
        assert_eq!(problems(&json!({ "order": "${request.body" })).len(), 1);
    }

    #[test]
    fn a_tags_name_is_plain_and_they_are_few() {
        for name in ["", "1st", "@batch", "with space", &"n".repeat(41)] {
            assert_eq!(problems(&json!({ name: "x" })).len(), 1, "{name}");
        }
        let many: serde_json::Map<String, Value> =
            (0..9).map(|n| (format!("t{n}"), json!("x"))).collect();
        assert!(problems(&Value::Object(many))[0].contains("at most 8"));
    }
}
