//! blok.json `"ai"` (BLOK-424): what a model's tokens cost, and what the runs of some workflows
//! may spend on models in a month.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::contract::NodeContract;
use crate::runs_trigger::fits;
use crate::schema::JsonSchema;

/// `"ai": { "prices": { "gpt-x": [{ .. }] }, "limits": { "support": { .. } } }`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AiConfig {
    /// By model, or by how its name begins (`claude-haiku-*`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub prices: BTreeMap<String, Vec<AiPrice>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub limits: BTreeMap<String, AiLimit>,
}

/// Money for a million tokens, from a day on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AiPrice {
    /// `2026-12-01`.
    pub since: String,
    pub input: f64,
    #[serde(default)]
    pub output: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AiLimit {
    /// The workflows whose runs count; every one when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflows: Option<Vec<String>>,
    pub per_month: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warn_at: Option<f64>,
}

/// The tokens of one call, as its node reports them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AiTokens {
    pub input: i64,
    pub output: i64,
    pub cache_read: i64,
    pub cache_write: i64,
}

impl AiConfig {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.prices.is_empty() && self.limits.is_empty()
    }

    /// What `model` costs on `day` (`2026-12-26`): the price under its own name, else under the
    /// longest beginning of it.
    #[must_use]
    pub fn price(&self, model: &str, day: &str) -> Option<&AiPrice> {
        let begins = |(name, prices)| -> Option<(usize, &Vec<AiPrice>)> {
            let name: &String = name;
            let start = name.strip_suffix('*')?;
            model.starts_with(start).then_some((start.len(), prices))
        };
        let prices = self.prices.get(model).or_else(|| {
            let longest = self.prices.iter().filter_map(begins);
            longest
                .max_by_key(|(len, _)| *len)
                .map(|(_, prices)| prices)
        })?;
        let begun = prices.iter().filter(|price| price.since.as_str() <= day);
        begun.max_by_key(|price| price.since.as_str())
    }

    /// The limits the runs of workflow `id` spend from, by name.
    pub fn limits_of<'a>(&'a self, id: &'a str) -> impl Iterator<Item = (&'a str, &'a AiLimit)> {
        let limits = self.limits.iter().filter(|(_, limit)| limit.counts(id));
        limits.map(|(name, limit)| (name.as_str(), limit))
    }

    /// What is wrong with it, one message each.
    #[must_use]
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        for (model, prices) in &self.prices {
            let at = format!("blok.json ai.prices.{model}");
            if model.strip_suffix('*').unwrap_or(model).contains('*') {
                out.push(format!("{at}: \"*\" goes at the end of the name only."));
            }
            if prices.is_empty() {
                out.push(format!("{at}: has no price."));
            }
            for price in prices {
                if !is_day(&price.since) {
                    let since = &price.since;
                    out.push(format!(
                        "{at}: since \"{since}\" is not a day (2026-12-01)."
                    ));
                }
                let given = [
                    Some(price.input),
                    Some(price.output),
                    price.cache_read,
                    price.cache_write,
                ];
                if given
                    .into_iter()
                    .flatten()
                    .any(|p| !(0.0..=1e6).contains(&p))
                {
                    out.push(format!(
                        "{at}: a price goes from 0 to 1000000 for a million tokens."
                    ));
                }
            }
        }
        for (name, limit) in &self.limits {
            let at = format!("blok.json ai.limits.{name}");
            if !(limit.per_month > 0.0 && limit.per_month <= 1e9) {
                out.push(format!(
                    "{at}: perMonth must be more than 0, up to 1000000000."
                ));
            }
            if !(limit.warn_share() > 0.0 && limit.warn_share() <= 1.0) {
                out.push(format!("{at}: warnAt is a share, more than 0 and up to 1."));
            }
            if limit.workflows.as_ref().is_some_and(Vec::is_empty) {
                out.push(format!(
                    "{at}: workflows is empty, so nothing counts. Leave it out or name one."
                ));
            }
        }
        if !self.limits.is_empty() && self.prices.is_empty() {
            out.push(
                "blok.json ai.limits: a limit counts money, and ai.prices has no price.".to_owned(),
            );
        }
        out
    }
}

impl AiLimit {
    #[must_use]
    pub fn counts(&self, id: &str) -> bool {
        let names = self.workflows.as_ref();
        names.is_none_or(|names| names.iter().any(|name| fits(name, id)))
    }

    #[must_use]
    pub fn warn_share(&self) -> f64 {
        self.warn_at.unwrap_or(0.8)
    }

    #[must_use]
    pub fn nanos(&self) -> i64 {
        whole(self.per_month * 1e9)
    }
}

impl AiPrice {
    /// What `tokens` cost, in billionths of the currency, rounded once.
    #[must_use]
    pub fn cost(&self, tokens: AiTokens) -> i64 {
        // A millionth of the price is the price of a token: 1e12 of it is an integer, so the sum
        // is exact up to six decimals of a price.
        let parts = [
            (tokens.input, self.input),
            (tokens.output, self.output),
            (tokens.cache_read, self.cache_read.unwrap_or(self.input)),
            (tokens.cache_write, self.cache_write.unwrap_or(self.input)),
        ];
        let each = parts.map(|(n, price)| i128::from(n) * i128::from(whole(price * 1e6)));
        let trillionths: i128 = each.iter().sum();
        i64::try_from((trillionths + 500) / 1_000).unwrap_or(i64::MAX)
    }
}

impl AiTokens {
    /// The `usage` a model node answers: `{input, output, cacheRead, cacheWrite}`, or
    /// `{inputTokens, outputTokens}` as older ones say it.
    #[must_use]
    pub fn of(usage: &Value) -> Option<Self> {
        let read = |names: [&str; 2]| {
            let found = names.iter().find_map(|name| usage.get(name)?.as_i64());
            found.map(|n| n.max(0))
        };
        let (input, output) = (
            read(["input", "inputTokens"]),
            read(["output", "outputTokens"]),
        );
        if input.is_none() && output.is_none() {
            return None;
        }
        Some(Self {
            input: input.unwrap_or(0),
            output: output.unwrap_or(0),
            cache_read: read(["cacheRead", "cacheReadTokens"]).unwrap_or(0),
            cache_write: read(["cacheWrite", "cacheWriteTokens"]).unwrap_or(0),
        })
    }
}

/// Whether the node calls a model and says what that used: its input names a `model` and its
/// output has a `usage` with the tokens it read. The family interfaces `llm/*` ask for both.
#[must_use]
pub fn reports_ai_usage(contract: &NodeContract) -> bool {
    let has = |schema: &JsonSchema, name: &str| {
        let properties = schema.properties.as_ref();
        properties.is_some_and(|all| all.contains_key(name))
    };
    let usage = contract.output.properties.as_ref();
    let usage = usage.and_then(|all| all.get("usage"));
    has(&contract.input, "model")
        && usage.is_some_and(|usage| has(usage, "input") || has(usage, "inputTokens"))
}

fn is_day(text: &str) -> bool {
    chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").is_ok() && text.len() == 10
}

#[allow(clippy::cast_possible_truncation)] // `problems` bounds what comes here
fn whole(n: f64) -> i64 {
    n.round() as i64
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    fn config(value: Value) -> AiConfig {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn a_price_is_the_latest_that_began_under_the_closest_name() {
        let ai = config(json!({ "prices": {
            "big-*": [{ "since": "2026-01-01", "input": 9 }],
            "big-one-*": [{ "since": "2026-06-01", "input": 4 }, { "since": "2026-01-01", "input": 5 }],
            "big-one-mini": [{ "since": "2026-01-01", "input": 1 }],
        } }));
        let input = |model, day| ai.price(model, day).map(|p| p.input);
        assert_eq!(input("big-one-2026", "2026-12-26"), Some(4.0));
        assert_eq!(input("big-one-2026", "2026-05-31"), Some(5.0));
        assert_eq!(input("big-one-2026", "2025-12-31"), None);
        assert_eq!(input("big-one-mini", "2026-12-26"), Some(1.0));
        assert_eq!(input("big-two", "2026-12-26"), Some(9.0));
        assert_eq!(input("small", "2026-12-26"), None);
        assert_eq!(ai.problems(), Vec::<String>::new());
    }

    #[test]
    fn a_cost_is_exact_to_a_billionth() {
        let price = |value| serde_json::from_value::<AiPrice>(value).unwrap();
        let full = price(
            json!({ "since": "2026-01-01", "input": 3, "output": 15, "cacheRead": 0.3, "cacheWrite": 3.75 }),
        );
        let usage = json!({ "input": 1000, "output": 200, "cacheRead": 10_000, "cacheWrite": 400 });
        let tokens = AiTokens::of(&usage).unwrap();
        // 0.003 + 0.003 + 0.003 + 0.0015
        assert_eq!(full.cost(tokens), 10_500_000);
        let cheap = price(json!({ "since": "2026-01-01", "input": 0.02 }));
        let ten = AiTokens::of(&json!({ "inputTokens": 10 })).unwrap();
        assert_eq!(cheap.cost(ten), 200);
        // Without a price of its own, what came from the cache costs as what was read.
        assert_eq!(
            cheap.cost(AiTokens {
                cache_read: 10,
                ..ten
            }),
            400
        );
        assert_eq!(AiTokens::of(&json!({ "searchUnits": 1 })), None);
    }

    #[test]
    fn a_broken_config_is_said() {
        let ai = config(json!({
            "prices": { "a*b": [{ "since": "1/12/2026", "input": -1 }], "c": [] },
            "limits": { "x": { "perMonth": 0, "warnAt": 2, "workflows": [] } }
        }));
        let found = ai.problems().join("\n");
        for part in [
            "the end of the name",
            "is not a day",
            "a price goes",
            "has no price",
            "perMonth must",
            "warnAt is",
            "nothing counts",
        ] {
            assert!(found.contains(part), "{part}: {found}");
        }
        let unpriced = config(json!({ "limits": { "x": { "perMonth": 5 } } }));
        assert!(unpriced.problems()[0].contains("ai.prices has no price"));
    }

    #[test]
    fn a_model_node_is_known_by_its_contract() {
        let contract = |input: Value, output: Value| -> NodeContract {
            serde_json::from_value(
                json!({ "id": "a/b@1", "description": "d", "input": input, "output": output }),
            )
            .unwrap()
        };
        let of =
            |name: &str, inner: Value| json!({ "type": "object", "properties": { name: inner } });
        let text = json!({ "type": "string" });
        let tokens = |name: &str| of("usage", of(name, json!({ "type": "integer" })));
        let model = of("model", text.clone());
        assert!(reports_ai_usage(&contract(model.clone(), tokens("input"))));
        assert!(reports_ai_usage(&contract(
            model.clone(),
            tokens("inputTokens")
        )));
        assert!(!reports_ai_usage(&contract(
            model.clone(),
            tokens("searchUnits")
        )));
        assert!(!reports_ai_usage(&contract(
            model,
            of("text", text.clone())
        )));
        assert!(!reports_ai_usage(&contract(
            of("plan", text),
            tokens("input")
        )));
    }

    #[test]
    fn a_limit_counts_the_workflows_it_names() {
        let ai = config(
            json!({ "limits": { "all": { "perMonth": 9 }, "support": { "perMonth": 5, "workflows": ["support/*"] } } }),
        );
        let of = |id| {
            ai.limits_of(id)
                .map(|(name, _)| name.to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(of("workflows/support/answer@1"), ["all", "support"]);
        assert_eq!(of("workflows/sales/draft@1"), ["all"]);
    }
}
