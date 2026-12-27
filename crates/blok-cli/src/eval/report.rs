//! A round as the terminal shows it.

use std::fmt::Write as _;

use super::round::{Comparison, Round, Spent};

/// Cases listed under "Worse" and "Better".
const LISTED: usize = 10;

pub(crate) fn money(cost: f64) -> String {
    let text = format!("{cost:.6}");
    let short = text.trim_end_matches('0');
    // Two decimals at least, as money reads.
    let decimals = short.len() - short.find('.').map_or(0, |dot| dot + 1);
    match decimals {
        0 => format!("{short}00"),
        1 => format!("{short}0"),
        _ => short.to_owned(),
    }
}

fn percent(score: f64) -> String {
    format!("{:.1}%", score * 100.0)
}

pub(crate) fn render(round: &Round, compared: Option<&Comparison>) -> String {
    let mut out = String::new();
    let models = models(&round.models);
    let asked = match round.cases.len() {
        1 => "1 case".to_owned(),
        n => format!("{n} cases"),
    };
    let _ = writeln!(out, "{}: {asked}, {models}", round.workflow);
    let _ = writeln!(out);
    let wide = round
        .metrics
        .keys()
        .map(String::len)
        .max()
        .unwrap_or(0)
        .max(6);
    let _ = writeln!(
        out,
        "  {:wide$}  {:>7}  {:>7}  {:>7}",
        "", "score", "before", "change"
    );
    for (name, mean) in &round.metrics {
        let moved = compared.and_then(|c| c.metrics.get(name));
        let (before, change) = moved.map_or((String::new(), String::new()), |m| {
            (
                percent(m.before),
                format!("{:+.1}", (m.now - m.before) * 100.0),
            )
        });
        let line = format!(
            "  {name:wide$}  {:>7}  {before:>7}  {change:>7}",
            percent(mean.average)
        );
        let _ = writeln!(out, "{}", line.trim_end());
    }
    let _ = writeln!(out, "\n  cost {}", cost(&round.spent, compared));
    if let Some(compared) = compared {
        out.push_str(&changes(round, compared));
    }
    out.push_str(&errors(round));
    out
}

fn models(models: &[String]) -> String {
    match models {
        [] => "no model asked".to_owned(),
        models => models.join(", "),
    }
}

fn cost(spent: &Spent, compared: Option<&Comparison>) -> String {
    let (read, written) = (spent.input_tokens, spent.output_tokens);
    let tokens = format!("{read} tokens in, {written} out");
    let before = compared.map_or(String::new(), |c| {
        format!(" (before {})", money(c.cost_before))
    });
    match spent.unpriced_calls {
        0 => format!("{}{before}, {tokens}", money(spent.cost)),
        n if n == spent.calls => {
            format!("unknown (blok.json \"ai\".\"prices\" has no price for it), {tokens}")
        }
        n => format!(
            "{}{before}, {tokens}; {n} calls have no price in blok.json \"ai\".\"prices\"",
            money(spent.cost)
        ),
    }
}

fn changes(round: &Round, compared: &Comparison) -> String {
    let mut out = format!("  before is the round of {}", compared.at);
    if compared.workflow_changed {
        out.push_str("; the workflow changed since");
    }
    if compared.models_before != round.models {
        let _ = write!(out, "; it asked {}", models(&compared.models_before));
    }
    out.push('\n');
    if compared.not_compared > 0 {
        let _ = writeln!(
            out,
            "  new or changed cases, not in the change: {}",
            compared.not_compared
        );
    }
    let (worse, better): (Vec<_>, Vec<_>) =
        compared.cases.iter().partition(|(_, _, was, is)| is < was);
    for (title, cases) in [("Worse", worse), ("Better", better)] {
        if cases.is_empty() {
            continue;
        }
        let _ = writeln!(out, "\n{title}:");
        for (case, metric, was, is) in cases.iter().take(LISTED) {
            let why = round.cases.iter().find(|c| c.name == *case);
            let why = why.and_then(|c| c.why.get(metric).or(c.error.as_ref()));
            let why = why.map_or(String::new(), |why| format!(": {why}"));
            let _ = writeln!(
                out,
                "  {case}, {metric} {} to {}{why}",
                percent(*was),
                percent(*is)
            );
        }
        if cases.len() > LISTED {
            let _ = writeln!(out, "  and {} more", cases.len() - LISTED);
        }
    }
    out
}

fn errors(round: &Round) -> String {
    let failed: Vec<_> = round
        .cases
        .iter()
        .filter_map(|c| Some((&c.name, c.error.as_ref()?)))
        .collect();
    if failed.is_empty() {
        return String::new();
    }
    let mut out = format!(
        "\nEnded with an error, which scores 0 ({}):\n",
        failed.len()
    );
    for (name, error) in failed.iter().take(LISTED) {
        let _ = writeln!(out, "  {name}: {error}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::money;

    #[test]
    fn money_keeps_what_a_small_cost_has() {
        assert_eq!(money(0.0), "0.00");
        assert_eq!(money(1.5), "1.50");
        assert_eq!(money(0.001_234), "0.001234");
    }
}
