//! Grafana dashboard JSON → BLOK dashboard (`dashboards/<name>.json`, CLOUD-13), for
//! `blokctl obs import-grafana` and the BLOK overview `obs add dashboards --backend blok`
//! writes. The same mapping runs in Studio (`apps/studio/src/lib/grafanaImport.ts`); both are
//! checked against `tests/fixtures/grafana-import/`, so change them together.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

/// Where a dashboard in `dashboards/` finds the schema `blokctl check` writes.
pub const DASHBOARD_SCHEMA_REF: &str = "../.blok/dashboard.schema.json";
/// What `$__rate_interval` and `$__interval` become.
pub const FIXED_INTERVAL: &str = "5m";

static INTERVAL: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"\$\{?(__rate_interval|__interval)\}?").ok());
static OR_VECTOR: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?s)^(.*\S)\s+or\s+vector\(\s*(-?[0-9.]+)\s*\)\s*$").ok());
static LOG_SELECTOR: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^\s*\{([^}]*)\}").ok());
static LOG_MATCHER: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r#"([A-Za-z_][A-Za-z0-9_]*)\s*=\s*"([^"]*)""#).ok());
static LOG_FILTER: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r#"\|=\s*"([^"]*)""#).ok());

/// A converted dashboard and what did not convert.
#[derive(Debug, Clone, PartialEq)]
pub struct GrafanaImport {
    pub dashboard: Value,
    pub warnings: Vec<String>,
}

/// A panel's place on the 24-column grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Grid {
    pub x: i64,
    pub y: i64,
    pub w: i64,
    pub h: i64,
}

/// A position as Grafana gave it; a missing coordinate takes the default.
#[derive(Debug, Clone, Copy, Default)]
struct RawGrid {
    x: Option<f64>,
    y: Option<f64>,
    w: Option<f64>,
    h: Option<f64>,
}

struct Ctx {
    warnings: Vec<String>,
    interval_replaced: bool,
}

struct Flat<'a> {
    panel: &'a Map<String, Value>,
    grid: Option<RawGrid>,
}

fn s(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str).filter(|t| !t.is_empty())
}

fn n(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64).filter(|f| f.is_finite())
}

fn arr(v: Option<&Value>) -> &[Value] {
    v.and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

/// A float as an integer, saturating (grid positions and ids are small).
#[allow(clippy::cast_possible_truncation)]
fn int(f: f64) -> i64 {
    f.trunc()
        .clamp(-9_007_199_254_740_992.0, 9_007_199_254_740_992.0) as i64
}

/// A whole number as an integer, anything else as a float (as JSON.stringify writes them).
fn number(f: f64) -> Value {
    if f.fract() == 0.0 && f.abs() < 9_007_199_254_740_992.0 {
        json!(int(f))
    } else {
        json!(f)
    }
}

fn clamp_grid(raw: Option<RawGrid>) -> Grid {
    let raw = raw.unwrap_or_default();
    let w = int(raw.w.unwrap_or(12.0)).clamp(1, 24);
    let x = int(raw.x.unwrap_or(0.0)).clamp(0, 24 - w);
    let h = int(raw.h.unwrap_or(8.0)).max(1);
    let y = int(raw.y.unwrap_or(0.0)).max(0);
    Grid { x, y, w, h }
}

fn collides(a: &Grid, b: &Grid) -> bool {
    a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
}

/// Clamps every position, then places them top to bottom (by y, then x, then input order),
/// pushing a panel that overlaps one already placed below it (Studio's `resolveOverlaps`).
fn resolve_overlaps(items: &[Option<RawGrid>]) -> Vec<Grid> {
    let clamped: Vec<Grid> = items.iter().map(|g| clamp_grid(*g)).collect();
    let mut order: Vec<usize> = (0..clamped.len()).collect();
    order.sort_by_key(|&i| (clamped[i].y, clamped[i].x, i));
    let mut placed: Vec<Grid> = Vec::new();
    let mut out = clamped.clone();
    for i in order {
        let mut p = clamped[i];
        loop {
            let bottom = placed
                .iter()
                .filter(|q| collides(&p, q))
                .map(|q| q.y + q.h)
                .max();
            match bottom {
                Some(b) => p.y = b,
                None => break,
            }
        }
        placed.push(p);
        out[i] = p;
    }
    out
}

fn grid_of(panel: &Map<String, Value>, offset: f64) -> Option<RawGrid> {
    let g = panel.get("gridPos")?.as_object()?;
    Some(RawGrid {
        x: n(g.get("x")),
        y: n(g.get("y")).map(|y| y + offset),
        w: n(g.get("w")),
        h: n(g.get("h")),
    })
}

fn grid_y(panel: &Map<String, Value>) -> f64 {
    panel
        .get("gridPos")
        .and_then(Value::as_object)
        .and_then(|g| n(g.get("y")))
        .unwrap_or(0.0)
}

/// The (y, height) of each collapsed row: its hidden panels push what follows down.
fn collapsed_rows(panels: &[Value]) -> Vec<(f64, f64)> {
    let mut out = Vec::new();
    for p in panels.iter().filter_map(Value::as_object) {
        if p.get("type").and_then(Value::as_str) != Some("row")
            || p.get("collapsed").and_then(Value::as_bool) != Some(true)
        {
            continue;
        }
        let row_y = grid_y(p);
        let mut bottom = row_y + 1.0;
        for child in arr(p.get("panels")).iter().filter_map(Value::as_object) {
            if let Some(g) = child.get("gridPos").and_then(Value::as_object) {
                let end = n(g.get("y")).unwrap_or(0.0) + n(g.get("h")).unwrap_or(0.0);
                bottom = bottom.max(end);
            }
        }
        out.push((row_y, bottom - (row_y + 1.0)));
    }
    out
}

/// Panels of a schema ≥ 16 dashboard, rows flattened.
fn flatten_panels(panels: &[Value]) -> Vec<Flat<'_>> {
    let collapsed = collapsed_rows(panels);
    let offset = |y: f64| -> f64 {
        collapsed
            .iter()
            .filter(|(ry, _)| *ry < y)
            .map(|(_, h)| h)
            .sum()
    };
    let mut out = Vec::new();
    for p in panels.iter().filter_map(Value::as_object) {
        let off = offset(grid_y(p));
        if p.get("type").and_then(Value::as_str) == Some("row") {
            for child in arr(p.get("panels")).iter().filter_map(Value::as_object) {
                out.push(Flat {
                    panel: child,
                    grid: grid_of(child, off),
                });
            }
            continue;
        }
        out.push(Flat {
            panel: p,
            grid: grid_of(p, off),
        });
    }
    out
}

/// `parseInt`: the leading integer of a string such as `250px`.
fn leading_int(text: &str) -> Option<f64> {
    let t = text.trim_start();
    let (sign, digits) = match t.strip_prefix('-') {
        Some(rest) => (-1.0, rest),
        None => (1.0, t.strip_prefix('+').unwrap_or(t)),
    };
    let end = digits
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(digits.len());
    digits[..end].parse::<f64>().ok().map(|v| sign * v)
}

/// Panels of an old (schema < 16) dashboard: `rows[].panels[]` with a 12-column `span`.
fn flatten_legacy_rows(rows: &[Value]) -> Vec<Flat<'_>> {
    let mut out = Vec::new();
    let mut y = 0.0_f64;
    for row in rows.iter().filter_map(Value::as_object) {
        let raw_height = match row.get("height") {
            Some(Value::String(t)) => leading_int(t),
            other => n(other),
        };
        let h = match raw_height {
            Some(v) if v > 0.0 => (v / 30.0).ceil(),
            _ => 8.0,
        };
        let mut x = 0.0_f64;
        let mut used = false;
        for p in arr(row.get("panels")).iter().filter_map(Value::as_object) {
            let w = (n(p.get("span")).unwrap_or(6.0) * 2.0)
                .round()
                .clamp(1.0, 24.0);
            if x + w > 24.0 {
                y += h;
                x = 0.0;
            }
            let grid = RawGrid {
                x: Some(x),
                y: Some(y),
                w: Some(w),
                h: Some(h),
            };
            out.push(Flat {
                panel: p,
                grid: Some(grid),
            });
            x += w;
            used = true;
        }
        if used {
            y += h;
        }
    }
    out
}

fn replace_intervals(expr: &str, ctx: &mut Ctx) -> String {
    let Some(re) = INTERVAL.as_ref() else {
        return expr.to_owned();
    };
    let out = re.replace_all(expr, FIXED_INTERVAL).into_owned();
    if out != expr {
        ctx.interval_replaced = true;
    }
    out
}

/// The panel's `PromQL` queries, and the `N` of a trailing `or vector(N)` taken off one.
fn metric_queries(
    panel: &Map<String, Value>,
    label: &str,
    ctx: &mut Ctx,
) -> (Vec<Value>, Option<String>) {
    let mut queries = Vec::new();
    let mut no_value: Option<String> = None;
    for t in arr(panel.get("targets"))
        .iter()
        .filter_map(Value::as_object)
    {
        if t.get("hide").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let Some(raw) = s(t.get("expr")) else {
            let reference = s(t.get("refId")).unwrap_or("?");
            ctx.warnings.push(format!(
                "{label}: target {reference} has no PromQL expression; dropped."
            ));
            continue;
        };
        let mut expr = replace_intervals(raw, ctx);
        if let Some(caps) = OR_VECTOR.as_ref().and_then(|re| re.captures(&expr)) {
            let head = caps.get(1).map(|m| m.as_str().to_owned());
            let value = caps.get(2).map(|m| m.as_str().to_owned());
            if let (Some(head), Some(value)) = (head, value) {
                expr = head;
                no_value.get_or_insert(value);
            }
        }
        let mut q = Map::new();
        q.insert("expr".to_owned(), json!(expr));
        if let Some(legend) = s(t.get("legendFormat")).filter(|l| *l != "__auto") {
            q.insert("legend".to_owned(), json!(legend));
        }
        queries.push(Value::Object(q));
    }
    (queries, no_value)
}

/// A `LogQL` target as a Studio logs search: `{app="x", level="error"} |= "text"`.
fn logs_queries(
    panel: &Map<String, Value>,
    label: &str,
    ctx: &mut Ctx,
) -> (Vec<Value>, Option<Value>) {
    let target = arr(panel.get("targets")).iter().find_map(|t| {
        let t = t.as_object()?;
        if t.get("hide").and_then(Value::as_bool) == Some(true) {
            return None;
        }
        s(t.get("expr"))
    });
    let Some(expr) = target else {
        return (Vec::new(), None);
    };
    let mut options = Map::new();
    let selector = LOG_SELECTOR.as_ref().and_then(|re| re.captures(expr));
    let mut rest = match selector.as_ref().and_then(|c| c.get(0)) {
        Some(m) => expr[m.end()..].to_owned(),
        None => expr.to_owned(),
    };
    let inner = selector
        .as_ref()
        .and_then(|c| c.get(1))
        .map_or("", |m| m.as_str());
    if let Some(re) = LOG_MATCHER.as_ref() {
        for caps in re.captures_iter(inner) {
            let key = caps.get(1).map_or("", |m| m.as_str());
            if key == "app" || key == "level" {
                let value = caps.get(2).map_or("", |m| m.as_str());
                options.insert(key.to_owned(), json!(value));
            }
        }
    }
    let mut text = String::new();
    let found = LOG_FILTER.as_ref().and_then(|re| {
        let caps = re.captures(&rest)?;
        Some((
            caps.get(0)?.as_str().to_owned(),
            caps.get(1)?.as_str().to_owned(),
        ))
    });
    if let Some((whole, filter)) = found {
        text = filter;
        rest = rest.replacen(&whole, "", 1);
    }
    if !rest.trim().is_empty() {
        ctx.warnings.push(format!(
            "{label}: LogQL beyond a label selector and one |= filter was dropped."
        ));
    }
    let options = (!options.is_empty()).then_some(Value::Object(options));
    (vec![json!({ "expr": text })], options)
}

fn thresholds_of(panel: &Map<String, Value>, defaults: &Map<String, Value>) -> Option<Value> {
    if let Some(steps) = defaults
        .get("thresholds")
        .and_then(Value::as_object)
        .and_then(|t| t.get("steps"))
        .and_then(Value::as_array)
    {
        let out: Vec<Value> = steps
            .iter()
            .filter_map(Value::as_object)
            .filter_map(|step| {
                let color = s(step.get("color"))?;
                let value = match step.get("value") {
                    Some(v) if n(Some(v)).is_some() => v.clone(),
                    _ => Value::Null,
                };
                Some(json!({ "value": value, "color": color }))
            })
            .collect();
        return (!out.is_empty()).then_some(Value::Array(out));
    }
    let text = panel
        .get("thresholds")
        .and_then(Value::as_str)
        .filter(|t| !t.trim().is_empty())?;
    let colors: Vec<&str> = arr(panel.get("colors"))
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let mut steps =
        vec![json!({ "value": null, "color": colors.first().copied().unwrap_or("green") })];
    let values = text
        .split(',')
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .filter_map(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite());
    for (i, v) in values.enumerate() {
        let color = colors.get(i + 1).copied().unwrap_or("red");
        steps.push(json!({ "value": number(v), "color": color }));
    }
    Some(Value::Array(steps))
}

fn panel_type(grafana: &str) -> Option<&'static str> {
    Some(match grafana {
        "timeseries" | "graph" => "timeseries",
        "stat" | "singlestat" => "stat",
        "gauge" => "gauge",
        "table" | "table-old" => "table",
        "bargauge" | "barchart" => "bar",
        "logs" => "logs",
        "text" => "text",
        _ => return None,
    })
}

/// Unit, decimals, range, no-value text and thresholds of a metric panel.
fn field_config(out: &mut Map<String, Value>, p: &Map<String, Value>, no_value: Option<String>) {
    let empty = Map::new();
    let defaults = p
        .get("fieldConfig")
        .and_then(Value::as_object)
        .and_then(|f| f.get("defaults"))
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let first_axis = arr(p.get("yaxes")).first().and_then(Value::as_object);
    let unit = s(defaults.get("unit"))
        .or_else(|| first_axis.and_then(|a| s(a.get("format"))))
        .or_else(|| s(p.get("format")));
    if let Some(unit) = unit {
        out.insert("unit".to_owned(), json!(unit));
    }
    let decimals = n(defaults.get("decimals")).or_else(|| n(p.get("decimals")));
    if let Some(d) = decimals.filter(|d| d.fract() == 0.0) {
        out.insert("decimals".to_owned(), number(d));
    }
    for key in ["min", "max"] {
        if let Some(v) = defaults.get(key).filter(|v| n(Some(v)).is_some()) {
            out.insert(key.to_owned(), v.clone());
        }
    }
    let nv = s(defaults.get("noValue")).map(str::to_owned).or(no_value);
    if let Some(nv) = nv {
        out.insert("noValue".to_owned(), json!(nv));
    }
    if let Some(t) = thresholds_of(p, defaults) {
        out.insert("thresholds".to_owned(), t);
    }
}

fn convert_panel(p: &Map<String, Value>, ctx: &mut Ctx) -> Map<String, Value> {
    let grafana_type = s(p.get("type")).unwrap_or("");
    let title = p.get("title").and_then(Value::as_str).unwrap_or("");
    let label = format!("Panel \"{title}\"");
    let mut out = Map::new();
    out.insert("title".to_owned(), json!(title));
    if let Some(d) = s(p.get("description")) {
        out.insert("description".to_owned(), json!(d));
    }
    let kind = panel_type(grafana_type);
    let mut queries = Vec::new();
    match kind {
        None => {
            ctx.warnings.push(format!(
                "{label}: Grafana type \"{grafana_type}\" has no Studio equivalent; imported as a text placeholder."
            ));
            let content = format!(
                "Grafana panel type \"{grafana_type}\" is not supported in Studio yet; its queries are kept."
            );
            out.insert("content".to_owned(), json!(content));
            queries = metric_queries(p, &label, ctx).0;
        }
        Some("text") => {
            let from_options = p
                .get("options")
                .and_then(Value::as_object)
                .and_then(|o| o.get("content"))
                .and_then(Value::as_str);
            let content = from_options
                .or_else(|| p.get("content").and_then(Value::as_str))
                .unwrap_or("");
            out.insert("content".to_owned(), json!(content));
        }
        Some("logs") => {
            let (q, options) = logs_queries(p, &label, ctx);
            queries = q;
            if let Some(options) = options {
                out.insert("options".to_owned(), options);
            }
        }
        Some(_) => {
            let (q, no_value) = metric_queries(p, &label, ctx);
            queries = q;
            field_config(&mut out, p, no_value);
        }
    }
    if !queries.is_empty() {
        out.insert("queries".to_owned(), Value::Array(queries));
    }
    out.insert("type".to_owned(), json!(kind.unwrap_or("text")));
    out
}

fn convert_variable(v: &Map<String, Value>, ctx: &mut Ctx) -> Option<Value> {
    let name = s(v.get("name"))?;
    let kind = s(v.get("type")).unwrap_or("");
    if kind == "datasource" {
        return None;
    }
    let raw_query = match v.get("query") {
        Some(Value::Object(q)) => s(q.get("query")),
        other => s(other),
    };
    let default = v
        .get("current")
        .and_then(Value::as_object)
        .and_then(|c| s(c.get("value")))
        .filter(|d| *d != "$__all");
    let mut out = Map::new();
    out.insert("name".to_owned(), json!(name));
    if let Some(label) = s(v.get("label")) {
        out.insert("label".to_owned(), json!(label));
    }
    match kind {
        "query" => {
            if let Some(q) = raw_query.or_else(|| s(v.get("definition"))) {
                out.insert("query".to_owned(), json!(replace_intervals(q, ctx)));
            }
        }
        "custom" | "interval" => {
            let options: Vec<&str> = raw_query
                .unwrap_or("")
                .split(',')
                .map(str::trim)
                .filter(|o| !o.is_empty())
                .collect();
            out.insert("options".to_owned(), json!(options));
            if let Some(d) = default {
                out.insert("default".to_owned(), json!(d));
            }
        }
        "constant" => {
            out.insert(
                "options".to_owned(),
                json!(raw_query.into_iter().collect::<Vec<_>>()),
            );
            if let Some(q) = raw_query {
                out.insert("default".to_owned(), json!(q));
            }
        }
        _ => {
            ctx.warnings.push(format!(
                "Variable \"{name}\" of type \"{kind}\" is not supported; dropped."
            ));
            return None;
        }
    }
    out.insert("type".to_owned(), json!(kind));
    for flag in ["multi", "includeAll"] {
        if v.get(flag).and_then(Value::as_bool) == Some(true) {
            out.insert(flag.to_owned(), json!(true));
        }
    }
    Some(Value::Object(out))
}

/// Keeps each positive integer Grafana id the first time it appears; the rest count up from
/// the highest kept.
fn assign_ids(raw: &[Option<&Value>]) -> Vec<i64> {
    let mut used = std::collections::BTreeSet::new();
    let kept: Vec<Option<i64>> = raw
        .iter()
        .map(|r| {
            let id = int(n(*r).filter(|f| f.fract() == 0.0 && *f > 0.0)?);
            used.insert(id).then_some(id)
        })
        .collect();
    let mut next = used.last().map_or(1, |m| m + 1);
    kept.into_iter()
        .map(|id| {
            id.unwrap_or_else(|| {
                next += 1;
                next - 1
            })
        })
        .collect()
}

/// Converts a Grafana dashboard (or an API export `{ "dashboard": {...} }`).
pub fn import_grafana(input: &Value) -> Result<GrafanaImport, String> {
    let outer = input
        .as_object()
        .ok_or_else(|| "A Grafana dashboard is a JSON object.".to_owned())?;
    let root = outer
        .get("dashboard")
        .and_then(Value::as_object)
        .unwrap_or(outer);
    let mut ctx = Ctx {
        warnings: Vec::new(),
        interval_replaced: false,
    };
    let mut dashboard = Map::new();
    dashboard.insert("$schema".to_owned(), json!(DASHBOARD_SCHEMA_REF));
    let title = s(root.get("title")).unwrap_or("Imported dashboard");
    dashboard.insert("title".to_owned(), json!(title));
    for key in ["description", "refresh"] {
        if let Some(v) = s(root.get(key)) {
            dashboard.insert(key.to_owned(), json!(v));
        }
    }
    let time = root.get("time").and_then(Value::as_object);
    if let Some((from, to)) = time.and_then(|t| Some((s(t.get("from"))?, s(t.get("to"))?))) {
        dashboard.insert("time".to_owned(), json!({ "from": from, "to": to }));
    }
    let variables: Vec<Value> = root
        .get("templating")
        .and_then(Value::as_object)
        .map_or(&[][..], |t| arr(t.get("list")))
        .iter()
        .filter_map(Value::as_object)
        .filter_map(|v| convert_variable(v, &mut ctx))
        .collect();
    if !variables.is_empty() {
        dashboard.insert("variables".to_owned(), Value::Array(variables));
    }
    let flat = match root.get("panels").and_then(Value::as_array) {
        Some(panels) => flatten_panels(panels),
        None => flatten_legacy_rows(arr(root.get("rows"))),
    };
    let grids = resolve_overlaps(&flat.iter().map(|f| f.grid).collect::<Vec<_>>());
    let ids = assign_ids(&flat.iter().map(|f| f.panel.get("id")).collect::<Vec<_>>());
    let mut panels = Vec::with_capacity(flat.len());
    for ((f, grid), id) in flat.iter().zip(grids).zip(ids) {
        let mut panel = convert_panel(f.panel, &mut ctx);
        panel.insert("id".to_owned(), json!(id));
        let g = json!({ "x": grid.x, "y": grid.y, "w": grid.w, "h": grid.h });
        panel.insert("grid".to_owned(), g);
        panels.push(Value::Object(panel));
    }
    dashboard.insert("panels".to_owned(), Value::Array(panels));
    if ctx.interval_replaced {
        ctx.warnings.push(format!(
            "$__rate_interval and $__interval were replaced by a fixed {FIXED_INTERVAL}; adjust the range in the queries if the step needs another."
        ));
    }
    Ok(GrafanaImport {
        dashboard: Value::Object(dashboard),
        warnings: ctx.warnings,
    })
}

/// A file name for a dashboard: its title in kebab case (Studio's `dashboardFileName`).
pub fn dashboard_file_stem(title: &str) -> String {
    let mut out = String::new();
    for c in title.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "dashboard".to_owned()
    } else {
        trimmed.to_owned()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn fixtures() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/grafana-import")
    }

    /// The same expected files Studio's grafanaImport.test.ts checks.
    #[test]
    fn imports_every_fixture_as_studio_does() {
        for name in ["node-host", "legacy-rows", "blok-overview"] {
            let read = |ext: &str| -> Value {
                let path = fixtures().join(format!("{name}.{ext}.json"));
                serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
            };
            let got = import_grafana(&read("grafana")).unwrap();
            let want = read("blok");
            assert_eq!(got.dashboard, want["dashboard"], "{name}: dashboard");
            assert_eq!(json!(got.warnings), want["warnings"], "{name}: warnings");
        }
    }

    #[test]
    fn overlapping_panels_are_pushed_down() {
        let raw = |x: f64, y: f64, w: f64, h: f64| {
            Some(RawGrid {
                x: Some(x),
                y: Some(y),
                w: Some(w),
                h: Some(h),
            })
        };
        let grids = resolve_overlaps(&[raw(0.0, 0.0, 12.0, 4.0), raw(6.0, 2.0, 30.0, 2.0), None]);
        assert_eq!(
            grids[0],
            Grid {
                x: 0,
                y: 0,
                w: 12,
                h: 4
            }
        );
        assert_eq!(
            grids[2],
            Grid {
                x: 0,
                y: 4,
                w: 12,
                h: 8
            }
        );
        assert_eq!(
            grids[1],
            Grid {
                x: 0,
                y: 12,
                w: 24,
                h: 2
            }
        );
    }

    #[test]
    fn a_non_object_is_refused_and_file_names_are_kebab_case() {
        assert!(import_grafana(&json!([1])).is_err());
        assert_eq!(dashboard_file_stem("Blok 3 — gw / API"), "blok-3-gw-api");
        assert_eq!(dashboard_file_stem("***"), "dashboard");
    }
}
