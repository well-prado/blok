//! Counting a team's lines and summing a number in them, by a field or label and by time step,
//! from what the day indexes already hold: the term dictionary and postings of the value counted
//! by, and the `time` column. Nothing is read from the stored lines.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde::{Deserialize, Serialize};
use tantivy::postings::TermInfo;
use tantivy::query::{EnableScoring, Query as TantivyQuery, Weight};
use tantivy::schema::{Field, IndexRecordOption};
use tantivy::{DocId, SegmentReader};

use crate::Error;
use crate::index::{DayIndex, Fields, schema};
use crate::search::{Query, build, overlaps};

/// The most steps of time one count answers with.
pub const MAX_STEPS: usize = 2_000;
/// The most values of `by` one count answers with.
pub const MAX_GROUPS: usize = 100;
/// The most values of `by` among the matching lines that are compared to find the largest.
pub const MAX_VALUES: usize = 200_000;

/// The slot of the lines without the value counted by; the groups follow it, then [`Plan::rest`].
const UNSET: u8 = 0;

/// What to count: the lines a [`Query`] matches (its `limit` is not used).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Count {
    pub filter: Query,
    /// One group per value of this field (`level`, `app`, `environment`, `replica`, `source`,
    /// `trace_id`, `span_id`, `run_id`) or, any other name, of this label.
    pub by: Option<String>,
    /// Adds up this field or label instead of counting; lines where it is no number add nothing.
    pub sum: Option<String>,
    /// One point per step of this many ns, on whole multiples of it since the Unix epoch.
    pub step_ns: Option<i64>,
    /// The groups with the most lines to answer with (0: 20; capped at [`MAX_GROUPS`]).
    pub groups: usize,
}

/// The lines, or the sum, of one value of `by`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Group {
    /// `None`: the lines without it, or every line when nothing was grouped.
    pub value: Option<String>,
    pub lines: u64,
    /// The count, or the sum, over all the time asked for.
    pub total: f64,
    /// The start of each step (ns since the Unix epoch) and its value, empty steps as 0; empty
    /// without `step_ns`.
    pub points: Vec<(i64, f64)>,
}

/// The groups, most lines first, and what was left out of them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Counted {
    pub groups: Vec<Group>,
    /// The values of `by` past the asked number of groups, and their lines.
    pub other_values: usize,
    pub other_lines: u64,
}

/// Where the values of a field or label are in the index: the terms of `field` after `prefix`.
struct Values {
    field: Field,
    prefix: Vec<u8>,
}

impl Values {
    fn of(name: &str, f: &Fields) -> Self {
        let field = match name {
            "level" => f.level,
            "app" => f.app,
            "environment" => f.environment,
            "replica" => f.replica,
            "source" => f.source,
            "trace_id" => f.trace_id,
            "span_id" => f.span_id,
            "run_id" => f.run_id,
            _ => {
                return Values {
                    field: f.label,
                    prefix: format!("{name}=").into_bytes(),
                };
            }
        };
        Values {
            field,
            prefix: Vec::new(),
        }
    }

    /// Calls `each` with every value in the segment, in order, until it answers `false`.
    fn each(
        &self,
        reader: &SegmentReader,
        mut each: impl FnMut(&str, &TermInfo) -> Result<bool, Error>,
    ) -> Result<(), Error> {
        let index = reader.inverted_index(self.field)?;
        let mut terms = index.terms().range().ge(&self.prefix).into_stream()?;
        while terms.advance() {
            let Some(value) = terms.key().strip_prefix(self.prefix.as_slice()) else {
                break;
            };
            if !each(&String::from_utf8_lossy(value), terms.value())? {
                break;
            }
        }
        Ok(())
    }

    /// Writes `mark` at every line of the segment that holds the term.
    fn mark<T: Copy>(
        &self,
        reader: &SegmentReader,
        term: &TermInfo,
        mark: T,
        lines: &mut [T],
    ) -> Result<(), Error> {
        let index = reader.inverted_index(self.field)?;
        let mut postings =
            index.read_block_postings_from_terminfo(term, IndexRecordOption::Basic)?;
        while !postings.docs().is_empty() {
            for doc in postings.docs() {
                if let Some(line) = lines.get_mut(*doc as usize) {
                    *line = mark;
                }
            }
            postings.advance();
        }
        Ok(())
    }
}

/// One segment to read, and the query prepared for the index it is in.
struct Part {
    reader: SegmentReader,
    weight: Arc<dyn Weight>,
}

/// The steps the points fall in.
#[derive(Clone, Copy)]
struct Steps {
    first_ns: i64,
    step_ns: i64,
    count: usize,
}

/// What every segment is tallied by.
struct Plan {
    by: Option<Values>,
    sum: Option<Values>,
    steps: Steps,
    groups: Vec<String>,
}

impl Plan {
    /// The slot of the values that got no group.
    fn rest(&self) -> usize {
        self.groups.len() + 1
    }

    fn cells(&self) -> usize {
        (self.rest() + 1) * self.steps.count
    }
}

/// Lines and sums per cell: slot by slot, one cell per step.
struct Tally {
    lines: Vec<u64>,
    sums: Vec<f64>,
}

/// Counts over the days.
pub(crate) fn run(days: &[Arc<DayIndex>], count: &Count) -> Result<Counted, Error> {
    if count.step_ns.is_some_and(|step| step <= 0) {
        return Err(Error::InvalidQuery("the step must be positive".into()));
    }
    let built = build(&count.filter)?;
    let parts = parts(days, &count.filter, built.as_ref())?;
    let Some(steps) = steps(&parts, count)? else {
        return Ok(Counted::default());
    };
    let fields = schema().1;
    let by = count.by.as_deref().map(|name| Values::of(name, &fields));
    let limit = match count.groups {
        0 => 20,
        n => n.min(MAX_GROUPS),
    };
    let (groups, other_values) = match &by {
        Some(values) => largest(&parts, values, limit)?,
        None => (Vec::new(), 0),
    };
    let plan = Plan {
        by,
        sum: count.sum.as_deref().map(|name| Values::of(name, &fields)),
        steps,
        groups,
    };
    let mut total = Tally {
        lines: vec![0; plan.cells()],
        sums: vec![0.0; plan.cells()],
    };
    for tally in each_part(&parts, |part| tally(part, &plan))? {
        for (all, one) in total.lines.iter_mut().zip(tally.lines) {
            *all += one;
        }
        for (all, one) in total.sums.iter_mut().zip(tally.sums) {
            *all += one;
        }
    }
    Ok(counted(
        &plan,
        &total,
        count.step_ns.is_some(),
        other_values,
    ))
}

fn parts(
    days: &[Arc<DayIndex>],
    filter: &Query,
    built: &dyn TantivyQuery,
) -> Result<Vec<Part>, Error> {
    let mut parts = Vec::new();
    for day in days {
        let meta = day.meta();
        if meta.lines == 0 || !overlaps(&meta, filter) {
            continue;
        }
        let searcher = day.reader.searcher();
        let scoring = EnableScoring::disabled_from_searcher(&searcher);
        let weight: Arc<dyn Weight> = built.weight(scoring)?.into();
        for reader in searcher.segment_readers() {
            parts.push(Part {
                reader: reader.clone(),
                weight: Arc::clone(&weight),
            });
        }
    }
    // The largest first, so the last thread to finish is not one that started late.
    parts.sort_by_key(|part| std::cmp::Reverse(part.reader.max_doc()));
    Ok(parts)
}

/// Runs `work` on every segment, on as many threads as the machine has cores.
fn each_part<T: Send>(
    parts: &[Part],
    work: impl Fn(&Part) -> Result<T, Error> + Sync,
) -> Result<Vec<T>, Error> {
    let threads = std::thread::available_parallelism().map_or(1, usize::from);
    let next = AtomicUsize::new(0);
    let take = || {
        let mut done = Vec::new();
        while let Some(part) = parts.get(next.fetch_add(1, Ordering::Relaxed)) {
            done.push(work(part)?);
        }
        Ok::<_, Error>(done)
    };
    std::thread::scope(|scope| {
        let others: Vec<_> = (1..threads.min(parts.len()))
            .map(|_| scope.spawn(take))
            .collect();
        let mut done = take()?;
        for other in others {
            let theirs = other
                .join()
                .map_err(|_| Error::Corrupt("a counting thread panicked".into()))?;
            done.extend(theirs?);
        }
        Ok(done)
    })
}

/// The steps from the start asked for (else the first line's) to the end; `None`: no lines.
fn steps(parts: &[Part], count: &Count) -> Result<Option<Steps>, Error> {
    let mut range: Option<(i64, i64)> = None;
    for part in parts {
        let times = part.reader.fast_fields().i64("time")?;
        let (min, max) = (times.min_value(), times.max_value());
        range = Some(range.map_or((min, max), |(a, b)| (a.min(min), b.max(max))));
    }
    let Some((min, max)) = range else {
        return Ok(None);
    };
    let Some(step_ns) = count.step_ns else {
        return Ok(Some(Steps {
            first_ns: i64::MIN,
            step_ns: 0,
            count: 1,
        }));
    };
    let first = count.filter.start_ns.unwrap_or(min).div_euclid(step_ns);
    let last = count.filter.end_ns.map_or(max, |end| end.saturating_sub(1));
    let last = last.div_euclid(step_ns).max(first);
    let steps = last
        .checked_sub(first)
        .and_then(|n| usize::try_from(n).ok());
    match (steps, first.checked_mul(step_ns)) {
        (Some(n), Some(first_ns)) if n < MAX_STEPS => Ok(Some(Steps {
            first_ns,
            step_ns,
            count: n + 1,
        })),
        _ => Err(Error::InvalidQuery(format!(
            "more than {MAX_STEPS} steps: give a longer step or a shorter time range"
        ))),
    }
}

/// The `limit` values with the most matching lines, and how many more there are.
fn largest(parts: &[Part], values: &Values, limit: usize) -> Result<(Vec<String>, usize), Error> {
    let mut few = BTreeSet::new();
    for part in parts {
        values.each(&part.reader, |value, _| {
            few.insert(value.to_owned());
            Ok(few.len() <= limit)
        })?;
        if few.len() > limit {
            break;
        }
    }
    if few.len() <= limit {
        return Ok((few.into_iter().collect(), 0));
    }
    let mut lines: HashMap<String, u64> = HashMap::new();
    for part in each_part(parts, |part| lines_per_value(part, values))? {
        for (value, n) in part {
            *lines.entry(value).or_default() += n;
        }
        if lines.len() > MAX_VALUES {
            return Err(too_many_values());
        }
    }
    let mut ranked: Vec<(String, u64)> = lines.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let others = ranked.len().saturating_sub(limit);
    ranked.truncate(limit);
    Ok((ranked.into_iter().map(|(value, _)| value).collect(), others))
}

fn too_many_values() -> Error {
    Error::InvalidQuery(format!(
        "more than {MAX_VALUES} different values to group by: narrow the search"
    ))
}

/// The matching lines of each value in one segment; values without one are left out.
fn lines_per_value(part: &Part, values: &Values) -> Result<Vec<(String, u64)>, Error> {
    let mut value_of: Vec<u32> = vec![0; part.reader.max_doc() as usize];
    let mut known: u32 = 0;
    values.each(&part.reader, |_, term| {
        known += 1;
        values.mark(&part.reader, term, known, &mut value_of)?;
        Ok(true)
    })?;
    let mut lines: Vec<u64> = vec![0; known as usize + 1];
    part.weight.for_each_no_score(&part.reader, &mut |docs| {
        for doc in docs {
            lines[value_of[*doc as usize] as usize] += 1;
        }
    })?;
    let mut found = Vec::new();
    let mut ord = 0;
    values.each(&part.reader, |value, _| {
        ord += 1;
        if lines[ord] > 0 {
            found.push((value.to_owned(), lines[ord]));
        }
        if found.len() > MAX_VALUES {
            return Err(too_many_values());
        }
        Ok(true)
    })?;
    Ok(found)
}

/// The slot of each line of the segment.
fn slots(part: &Part, plan: &Plan, by: &Values) -> Result<Vec<u8>, Error> {
    let slot = |n: usize| u8::try_from(n).map_err(|_| Error::Corrupt("too many groups".into()));
    let mut slots = vec![UNSET; part.reader.max_doc() as usize];
    let known: HashMap<&str, usize> = plan.groups.iter().map(String::as_str).zip(1..).collect();
    by.each(&part.reader, |value, term| {
        let at = known.get(value).copied().unwrap_or(plan.rest());
        by.mark(&part.reader, term, slot(at)?, &mut slots)?;
        Ok(true)
    })?;
    Ok(slots)
}

/// The number each line of the segment adds.
fn amounts(part: &Part, sum: &Values) -> Result<Vec<f64>, Error> {
    let mut amounts = vec![0.0; part.reader.max_doc() as usize];
    sum.each(&part.reader, |value, term| {
        if let Some(n) = value.parse::<f64>().ok().filter(|n| n.is_finite()) {
            sum.mark(&part.reader, term, n, &mut amounts)?;
        }
        Ok(true)
    })?;
    Ok(amounts)
}

fn tally(part: &Part, plan: &Plan) -> Result<Tally, Error> {
    let slots = plan.by.as_ref().map(|by| slots(part, plan, by));
    let slots = slots.transpose()?;
    let amounts = plan.sum.as_ref().map(|sum| amounts(part, sum));
    let amounts = amounts.transpose()?;
    let times = part.reader.fast_fields().i64("time")?.values;
    let mut tally = Tally {
        lines: vec![0; plan.cells()],
        sums: vec![0.0; plan.cells()],
    };
    let steps = plan.steps;
    let mut at: Vec<i64> = Vec::new();
    // Lines are in the order they came, so the next one is nearly always in the same step.
    let (mut step, mut from, mut to) = (0, i64::MAX, i64::MIN);
    let mut count = |docs: &[DocId]| {
        if steps.count > 1 {
            at.resize(docs.len(), 0);
            times.get_vals(docs, &mut at);
        }
        for (i, doc) in docs.iter().enumerate() {
            if steps.count > 1 {
                let time = at[i];
                if time < from || time >= to {
                    let n = time
                        .saturating_sub(steps.first_ns)
                        .div_euclid(steps.step_ns);
                    from = steps
                        .first_ns
                        .saturating_add(n.saturating_mul(steps.step_ns));
                    to = from.saturating_add(steps.step_ns);
                    step = usize::try_from(n).unwrap_or(0).min(steps.count - 1);
                }
            }
            let slot = slots.as_ref().map_or(UNSET, |s| s[*doc as usize]);
            let cell = usize::from(slot) * steps.count + step;
            tally.lines[cell] += 1;
            if let Some(amounts) = &amounts {
                tally.sums[cell] += amounts[*doc as usize];
            }
        }
    };
    part.weight.for_each_no_score(&part.reader, &mut count)?;
    Ok(tally)
}

/// Exact up to 2^53 lines.
#[allow(clippy::cast_precision_loss)]
fn number(lines: u64) -> f64 {
    lines as f64
}

fn counted(plan: &Plan, tally: &Tally, stepped: bool, other_values: usize) -> Counted {
    let steps = plan.steps;
    let group = |slot: usize, value: Option<String>| {
        let cells = slot * steps.count..(slot + 1) * steps.count;
        let lines = tally.lines[cells.clone()].iter().sum();
        let values: Vec<f64> = if plan.sum.is_some() {
            tally.sums[cells].to_vec()
        } else {
            tally.lines[cells].iter().map(|n| number(*n)).collect()
        };
        let total = values.iter().sum();
        let starts = std::iter::successors(Some(steps.first_ns), |at| {
            Some(at.saturating_add(steps.step_ns))
        });
        let points = if stepped {
            starts.zip(values).collect()
        } else {
            Vec::new()
        };
        Group {
            value,
            lines,
            total,
            points,
        }
    };
    let mut groups: Vec<Group> = plan
        .groups
        .iter()
        .zip(1..)
        .map(|(value, slot)| group(slot, Some(value.clone())))
        .chain([group(usize::from(UNSET), None)])
        .filter(|g| g.lines > 0)
        .collect();
    groups.sort_by(|a, b| b.lines.cmp(&a.lines).then_with(|| a.value.cmp(&b.value)));
    Counted {
        groups,
        other_values,
        other_lines: group(plan.rest(), None).lines,
    }
}
