//! `blokctl test --properties` (ADR 0040): checks the `properties` a contract declares against
//! inputs generated from its `input` schema, calling the real handler in its own language's
//! worker, and shrinks a breaking input to the smallest one that still breaks the property.

use std::time::Instant;

use blok_domain::{
    Answer, Balance, BlokError, JsonSchema, NodeContract, NodeProperty, Rng, Verdict, balance,
    generate, judge, shrink,
};
use blok_engine::CallOptions;
use serde_json::Value;

use crate::commands::node_test::{CaseReport, NodeTestFile, TestBench};

/// How many inputs a property run tries, and the seed they come from.
#[derive(Debug, Clone, Copy)]
pub struct PropertyRun {
    pub seed: u64,
    pub cases: u32,
}

impl Default for PropertyRun {
    fn default() -> Self {
        Self {
            seed: 1,
            cases: 200,
        }
    }
}

/// How many extra calls the shrinker may make for one broken property.
const SHRINK_BUDGET: usize = 400;

/// One property's tally over the generated inputs.
#[derive(Debug, Default)]
struct Tally {
    /// Outputs the property held on.
    held: u32,
    /// Declared errors the property allowed: they check nothing.
    errors: u32,
    broken: Option<(Value, String)>,
}

/// Checks every property of `contract`; one report per property.
pub(crate) async fn check_properties(
    bench: &TestBench,
    contract: &NodeContract,
    file: &NodeTestFile,
    run: PropertyRun,
) -> Vec<CaseReport> {
    let started = Instant::now();
    let caller = Caller {
        bench,
        contract,
        schema: file.generate.as_ref().unwrap_or(&contract.input),
        balance: file.balance.as_ref(),
        options: file_options(file),
    };
    let mut rng = Rng::for_node(run.seed, &contract.id);
    let mut tallies: Vec<Tally> = contract
        .properties
        .iter()
        .map(|_| Tally::default())
        .collect();
    let mut discarded = 0_u32;
    let mut refusal = None;
    for index in 0..run.cases {
        let size = index.saturating_mul(100) / run.cases.max(1);
        let mut input = generate(caller.schema, &mut rng, size);
        if let Some(spec) = caller.balance {
            balance(&mut input, spec, &mut rng);
        }
        let answer = caller.call(&input).await;
        if let Err(err) = &answer
            && err.code == "invalid_input"
        {
            discarded += 1;
            refusal.get_or_insert_with(|| err.message.clone());
            continue;
        }
        for (property, tally) in contract.properties.iter().zip(&mut tallies) {
            if tally.broken.is_none() {
                match caller.judge(property, &input, &answer) {
                    Verdict::Holds if answer.is_ok() => tally.held += 1,
                    Verdict::Holds => tally.errors += 1,
                    Verdict::Broken(why) => tally.broken = Some((input.clone(), why)),
                    Verdict::NotApplicable | Verdict::Discarded => {}
                }
            }
        }
    }
    let ctx = ReportContext {
        run,
        discarded,
        refusal,
        started,
    };
    let mut reports = Vec::new();
    for (property, tally) in contract.properties.iter().zip(tallies) {
        reports.push(caller.report(property, tally, &ctx).await);
    }
    reports
}

struct ReportContext {
    run: PropertyRun,
    discarded: u32,
    refusal: Option<String>,
    started: Instant,
}

fn file_options(file: &NodeTestFile) -> CallOptions {
    CallOptions {
        connect: file
            .connections
            .keys()
            .map(|handle| (handle.clone(), handle.clone()))
            .collect(),
        now_ms: crate::commands::node_test::fixed_now(file, None),
        as_step: true,
        ..CallOptions::default()
    }
}

struct Caller<'a> {
    bench: &'a TestBench,
    contract: &'a NodeContract,
    /// Where inputs come from: the test file's `generate`, else the contract's `input`.
    schema: &'a JsonSchema,
    /// The test file's `balance`: kept on the shrunk inputs too.
    balance: Option<&'a Balance>,
    options: CallOptions,
}

impl Caller<'_> {
    async fn call(&self, input: &Value) -> Result<Value, BlokError> {
        self.bench
            .call(&self.contract.id, input.clone(), self.options.clone())
            .await
    }

    fn judge(
        &self,
        property: &NodeProperty,
        input: &Value,
        answer: &Result<Value, BlokError>,
    ) -> Verdict {
        let answer = match answer {
            Ok(output) => Answer::Output(output),
            Err(err) => Answer::Error {
                code: &err.code,
                message: &err.message,
            },
        };
        judge(property, input, answer, |code| {
            self.contract.declares_error(code)
        })
    }

    /// Calls the node with `input`; the reason the property breaks, or `None` when it holds.
    async fn breaks(&self, property: &NodeProperty, input: &Value) -> Option<String> {
        let answer = self.call(input).await;
        match self.judge(property, input, &answer) {
            Verdict::Broken(why) => Some(why),
            _ => None,
        }
    }

    /// The smallest input the shrinker finds that still breaks `property`, with its reason.
    async fn shrink(
        &self,
        property: &NodeProperty,
        input: Value,
        why: String,
    ) -> (Value, String, u32) {
        let (mut current, mut reason, mut steps) = (input, why, 0_u32);
        let mut budget = SHRINK_BUDGET;
        'outer: while budget > 0 {
            for candidate in shrink(self.schema, &current) {
                if self.balance.is_some() && !self.keeps_balance(&current, &candidate) {
                    continue;
                }
                if budget == 0 {
                    break 'outer;
                }
                budget -= 1;
                if let Some(why) = self.breaks(property, &candidate).await {
                    (current, reason) = (candidate, why);
                    steps += 1;
                    continue 'outer;
                }
            }
            break;
        }
        (current, reason, steps)
    }

    /// A shrunk input of a balanced one must stay balanced (or the property would break on a
    /// refusal of its own making): every group adds up to what it did before.
    fn keeps_balance(&self, current: &Value, candidate: &Value) -> bool {
        self.balance
            .is_none_or(|spec| group_sums(current, spec) == group_sums(candidate, spec))
    }

    async fn report(
        &self,
        property: &NodeProperty,
        tally: Tally,
        ctx: &ReportContext,
    ) -> CaseReport {
        let name = format!("property \"{}\"", property.name);
        let mut report = CaseReport {
            name,
            ok: true,
            ms: 0,
            message: None,
            seed: Some(ctx.run.seed),
            counterexample: None,
        };
        if let Some((input, why)) = tally.broken {
            let (smallest, why, steps) = self.shrink(property, input, why).await;
            let answer = match self.call(&smallest).await {
                Ok(output) => format!("output: {output}"),
                Err(err) => format!("error: [{}] {}", err.code, err.message),
            };
            report.ok = false;
            report.message = Some(format!(
                "{why}\n  holds: {}\n  smallest input ({steps} shrink steps, seed {}): {smallest}\n  {answer}",
                property.holds, ctx.run.seed
            ));
            report.counterexample = Some(smallest);
        } else if ctx.discarded == ctx.run.cases {
            report.ok = false;
            report.message = Some(format!(
                "every generated input was refused by the input schema: {}",
                ctx.refusal.as_deref().unwrap_or("invalid_input")
            ));
        } else if tally.held == 0 {
            report.ok = false;
            report.message = Some(format!(
                "never checked on an output: of {} inputs, {} ended in a declared error and the rest had `when` false; narrow the inputs with \"generate\" in the test file",
                ctx.run.cases - ctx.discarded,
                tally.errors
            ));
        } else {
            report.message = Some(format!(
                "held on {} outputs ({} declared errors, {} discarded, seed {})",
                tally.held, tally.errors, ctx.discarded, ctx.run.seed
            ));
        }
        report.ms = ctx.started.elapsed().as_millis();
        report
    }
}

/// The sum of the balanced field per group, in group order.
fn group_sums(input: &Value, spec: &Balance) -> std::collections::BTreeMap<String, i128> {
    let mut sums = std::collections::BTreeMap::new();
    let lines = input.get(&spec.list).and_then(Value::as_array);
    for line in lines.into_iter().flatten() {
        let key = spec
            .by
            .as_ref()
            .and_then(|by| line.get(by))
            .map_or_else(String::new, Value::to_string);
        let amount = line.get(&spec.amount).and_then(Value::as_i64).unwrap_or(0);
        *sums.entry(key).or_insert(0) += i128::from(amount);
    }
    sums
}
