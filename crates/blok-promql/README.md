# blok-promql

The query side of BLOK's metrics (ADR 0047, CLOUD-11): a subset of PromQL evaluated with the
semantics of Prometheus 3, over any store that implements `SeriesSource`, answering in the
Prometheus HTTP API JSON shapes; and the scrape side, which turns another service's `/metrics` body
into samples labelled as Prometheus labels them.

The crate stores nothing and fetches nothing: `blok-tsdb` (or `MemorySource` in tests) holds the
series, and the server does the HTTP (`/api/v1/query`, `/api/v1/query_range`, scrape loops).

## Use

```rust
use blok_promql::{instant_query, range_query, error_json, SeriesSource};

fn query(src: &dyn SeriesSource, q: &str, t_ms: i64) -> (u16, String) {
    match instant_query(src, q, t_ms) {
        Ok(r) => (200, r.to_json()), // {"status":"success","data":{"resultType":..,"result":..}}
        Err(e) => (e.http_status(), error_json(&e)),
    }
}
```

- `trait SeriesSource { fn select(&self, matchers: &[Matcher], start_ms, end_ms) -> Result<Vec<Series>, Error> }`:
  every series matching all matchers, with its samples in `[start_ms, end_ms]`. `Series { labels:
  BTreeMap<String, String> (with __name__), samples: Vec<(i64 ms, f64)> }`. `Matcher::matches`
  implements `=`, `!=` and anchored `=~`/`!~` (a missing label matches as `""`). A staleness marker
  is stored as the NaN with bits `0x7ff0000000000002` (`stale_nan()`, `is_stale`).
- `instant_query(src, query, t_ms)` and `range_query(src, query, start_ms, end_ms, step_ms)`, or
  `Engine { lookback_ms }` for another lookback delta (5 m by default). Each selector's data is
  fetched once per query, for the whole window.
- `QueryResult::{Scalar, Vector, Matrix}` with `to_json()` (the whole success body, byte for byte as
  Prometheus writes it: timestamps `1700000000.500`, values `"0.1"`, `"+Inf"`, `"NaN"`),
  `data_json()` and `to_json_value()`. `error_json(&Error)` writes
  `{"status":"error","errorType":..,"error":..}`; `Error::http_status()` is 400 for `bad_data`
  (`Parse`, `BadRequest`), 422 for `unsupported_query` (`Unsupported`) and `execution` (`Eval`), 500
  for `internal` (`Source`).
- `scrape::{ScrapeTarget, parse_exposition, stale_markers}`: `ScrapeTarget { job, url, labels,
  interval }` (JSON interval `"15s"`), `parse_exposition(body)` for the text format 0.0.4,
  `target.apply(samples, scrape_ms)` adds `job`, `instance` (`host:port`) and the target labels (a
  clashing scraped label becomes `exported_<name>`, as `honor_labels: false`), `target.report(..)`
  writes `up`, `scrape_duration_seconds`, `scrape_samples_scraped`, and `stale_markers(prev, now, t)`
  ends the series that vanished since the last scrape.

## The subset

| PromQL | Supported |
| --- | --- |
| Selectors | `name`, `name{l="v", l!="v", l=~"re", l!~"re"}`, `{__name__=~"..."}`; at least one matcher that does not match `""` |
| Range selectors | `v[5m]`, durations `ms s m h d w y` combined (`1h30m`) |
| Modifiers | `offset 5m` (also negative) on selectors and range selectors |
| Literals | numbers (`1`, `1.5e3`, `0x1f`, `Inf`, `NaN`) |
| Functions | `rate`, `irate`, `increase`, `delta`, `idelta`, `histogram_quantile` (classic `le` buckets) |
| Aggregations | `sum`, `avg`, `max`, `min`, `count`, with `by (..)` / `without (..)` before or after the argument |
| Arithmetic | `+ - * / %` between scalars, vector and scalar, and two vectors one-to-one (`on (..)`, `ignoring (..)`) |
| Comparisons | `== != < <= > >=` as filters, or with `bool` |
| Set operators | `and`, `or`, `unless` between two vectors, with `on (..)` / `ignoring (..)` |
| Unary | `-v`, `+v`, parentheses |

Everything else is refused with `Error::Unsupported` (422 `unsupported_query`), never evaluated
differently: other functions (`abs`, `label_replace`, `*_over_time`, …), `topk`/`bottomk`/
`quantile`/`stddev`/`stdvar`/`count_values`/`group`/`limitk`, `^`, `atan2`,
`group_left`/`group_right`, subqueries, `@`, string literals, quoted metric names and native
histograms. A function name the subset does not know is reported the same way.

## Semantics (Prometheus 3.5)

- An instant selector takes each series' latest sample in `(t - 5m, t]`; a staleness marker there
  ends the series at once. A range selector takes `(t - range, t]` without markers.
- `rate`/`increase`/`delta` are Prometheus' `extrapolatedRate`: counter resets add the value before
  the drop, the result is extrapolated to the range boundaries when the first/last sample is within
  1.1× the average interval of them (else by half an interval), and a counter is never extrapolated
  below zero. `irate`/`idelta` use the last two samples.
- `histogram_quantile` is `BucketQuantile`: buckets sorted by `le`, `+Inf` required (else NaN), equal
  bounds merged, float noise and decreasing counts flattened, linear interpolation, the lowest bucket
  starting at 0 (or answering its own bound when that is `<= 0`), `q < 0` → `-Inf`, `q > 1` → `+Inf`.
- `sum` and `avg` use Kahan-Neumaier summation as Prometheus does. Functions, aggregations,
  arithmetic and `bool` comparisons drop `__name__`; a filter keeps it; two results with the same
  labels are an `execution` error ("vector cannot contain metrics with the same labelset").
- Range queries evaluate at `start, start + step, … ≤ end` (at most 11,000 points per series).

## Parity

`tests/parity.rs` compares 1,961 evaluations (53 queries × 37 times, 4,173 samples; those on the 1-minute grid also as range queries) with what
Prometheus 3.5.0's `promtool` computed on the same fixture, a 30-minute scrape shaped like BLOK's
`/metrics` (counter resets, a late series, missed scrapes, a staleness marker, a series that fades
after the lookback delta, BLOK's 14-bucket histograms, inconsistent and `+Inf`-less buckets).
Every value is equal within a relative 1e-9 (infinities and NaN exactly). See `tests/README.md` to
regenerate the fixtures.
