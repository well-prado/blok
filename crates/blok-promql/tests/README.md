# blok-promql tests

- `query.rs`: the parser (the subset, what is refused as unsupported, what is invalid), each
  function, aggregation and operator, lookback and staleness, counter resets, range queries and the
  JSON bodies, on small series worked out by hand.
- `parity.rs`: the ADR 0047 parity gate. `fixtures/parity_series.json` holds a 30-minute scrape
  shaped like BLOK's `/metrics`; `fixtures/parity_expected.json` holds what Prometheus computed for
  every query of the script at every evaluation time. The test runs each as an instant query, and
  the times on the 1-minute grid also as one range query, and requires every value to equal
  Prometheus' within a relative 1e-9.

## Regenerating the parity fixtures

The expectations come from Prometheus itself, through `promtool test rules`: the script feeds the
series as `input_series`, asks for an expectation that never holds, and records the values
`promtool` reports it got (printed with full precision).

```sh
# promtool ships in every Prometheus release tarball
V=3.5.0
curl -sSLO https://github.com/prometheus/prometheus/releases/download/v$V/prometheus-$V.linux-amd64.tar.gz
tar xzf prometheus-$V.linux-amd64.tar.gz
python3 crates/blok-promql/scripts/regen-parity.py --promtool prometheus-$V.linux-amd64/promtool
cargo test -p blok-promql --test parity
```

The series are generated from a fixed seed, so a run with the same Prometheus version rewrites the
same files. To add a case, add the query to `QUERIES` (or a series to `make_series`) in the script
and run it again; `generated_by` in `parity_expected.json` records the `promtool` version.
