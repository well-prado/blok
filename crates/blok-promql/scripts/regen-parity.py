#!/usr/bin/env python3
"""Regenerates the parity fixtures of blok-promql with Prometheus' own `promtool`.

    python3 crates/blok-promql/scripts/regen-parity.py --promtool /path/to/promtool

1. Writes tests/fixtures/parity_series.json: series shaped like BLOK's /metrics
   (crates/blok-server/src/metrics.rs): workflow run counters with a process restart (counter
   reset), a series that starts late, a gap of missed scrapes, a node counter ended by a staleness
   marker then restarted, two step-duration histograms on BLOK's 14 buckets, and a gauge. One
   sample every 15 s for 30 min, deterministic (seeded).
2. Runs every query of QUERIES at every evaluation time of EVAL_MS through `promtool test rules`
   with an expectation that can never hold, and reads the values Prometheus printed for "got".
3. Writes tests/fixtures/parity_expected.json, which tests/parity.rs compares with blok-promql
   (instant queries at every time, and one range query 0..30m step 1m) within a relative 1e-9.
"""

import argparse
import json
import os
import random
import re
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
FIXTURES = os.path.join(HERE, "..", "tests", "fixtures")
INTERVAL_MS = 15_000
POINTS = 121  # 0 .. 30 min
BUCKETS = ["1", "2.5", "5", "10", "25", "50", "100", "250", "500", "1000", "2500", "5000", "10000", "30000", "+Inf"]
RANGE_STEP_MS = 60_000
# Off-grid times too; 884_999 and 885_000 sit on the 5 m lookback edge of the `batch` gauge, whose
# last sample is at 585 s (no staleness marker).
EVAL_MS = list(range(0, 1_800_001, RANGE_STEP_MS)) + [457_000, 884_999, 885_000, 905_500, 1_351_234, 1_357_500]

QUERIES = [
    "rate(blok_workflow_runs_total[1m])",
    "rate(blok_workflow_runs_total[5m])",
    "increase(blok_workflow_runs_total[5m])",
    "irate(blok_workflow_runs_total[5m])",
    "rate(blok_node_calls_total[2m])",
    "delta(blok_http_requests_in_flight[2m])",
    "idelta(blok_http_requests_in_flight[2m])",
    "sum by (service) (rate(blok_workflow_runs_total[5m]))",
    "sum(rate(blok_workflow_runs_total[5m])) by (workflow, status)",
    "sum without (code) (increase(blok_workflow_runs_total[10m]))",
    "sum(rate(blok_workflow_runs_total[5m]))",
    "avg by (service) (blok_http_requests_in_flight)",
    "max(blok_http_requests_in_flight)",
    "min by (service) (blok_http_requests_in_flight)",
    "count by (workflow) (blok_workflow_runs_total)",
    "histogram_quantile(0.99, sum by (le, step) (rate(blok_step_duration_ms_bucket[5m])))",
    "histogram_quantile(0.5, rate(blok_step_duration_ms_bucket[5m]))",
    "histogram_quantile(0.9, sum by (le) (increase(blok_step_duration_ms_bucket[10m])))",
    'histogram_quantile(0.75, sum by (le) (rate(blok_step_duration_ms_bucket{step="validate"}[1m])))',
    "rate(blok_step_duration_ms_sum[5m]) / rate(blok_step_duration_ms_count[5m])",
    "histogram_quantile(0.01, rate(blok_step_duration_ms_bucket[5m]))",
    'histogram_quantile(1, sum by (le) (increase(blok_step_duration_ms_bucket{step="charge"}[30m])))',
    'histogram_quantile(0.999, sum by (le) (increase(blok_step_duration_ms_bucket{step="charge"}[30m])))',
    "histogram_quantile(0.1, rate(blok_legacy_latency_seconds_bucket[5m]))",
    "histogram_quantile(0.5, rate(blok_legacy_latency_seconds_bucket[5m]))",
    "histogram_quantile(0.9, blok_legacy_latency_seconds_bucket)",
    "histogram_quantile(0.5, blok_noinf_bucket)",
    "histogram_quantile(0.1, blok_temperature_delta_bucket)",
    "histogram_quantile(0.6, blok_temperature_delta_bucket)",
    "histogram_quantile(-0.5, blok_temperature_delta_bucket)",
    "histogram_quantile(1.5, blok_temperature_delta_bucket)",
    "histogram_quantile(NaN, blok_temperature_delta_bucket)",
    'sum(rate(blok_workflow_runs_total{status="error"}[5m])) / sum(rate(blok_workflow_runs_total[5m]))',
    "rate(blok_node_calls_total[5m]) * 60",
    "blok_node_calls_total",
    "blok_workflow_runs_total offset 5m",
    "rate(blok_workflow_runs_total[5m] offset 2m)",
    "blok_http_requests_in_flight > 5",
    "5 < blok_http_requests_in_flight",
    "blok_http_requests_in_flight >= bool 5",
    "-blok_http_requests_in_flight + 10",
    "2 * blok_http_requests_in_flight % 3",
    "1 / 3 + 2 * 4",
    'blok_workflow_runs_total{workflow=~"pay|ref.*",status!="error"}',
    'rate(blok_step_duration_ms_count{step="charge"}[5m]) - on(service, workflow) '
    'rate(blok_workflow_runs_total{status="ok",workflow="pay"}[5m])',
    'rate(blok_step_duration_ms_sum[5m]) / ignoring(le) rate(blok_step_duration_ms_count[5m])',
    'sum by (workflow) (rate(blok_workflow_runs_total{status="error"}[5m])) / '
    'sum by (workflow) (rate(blok_workflow_runs_total{status=~"ok|error"}[5m])) > 0.02 '
    'and sum by (workflow) (increase(blok_workflow_runs_total{status="error"}[5m])) >= 3',
    "blok_workflow_runs_total and on(service) blok_http_requests_in_flight > 5",
    "blok_http_requests_in_flight or blok_node_calls_total",
    "blok_workflow_runs_total or on(service) blok_node_calls_total",
    'blok_workflow_runs_total unless on(workflow) blok_workflow_runs_total{status="error"}',
    "blok_workflow_runs_total unless ignoring(code, status) blok_http_requests_in_flight",
    "blok_http_requests_in_flight > 5 or blok_http_requests_in_flight < 3 and blok_http_requests_in_flight",
]


def counter(rng, start, inc_max, reset_at=None, begin=0):
    values, v = [], 0
    for i in range(POINTS):
        if i < begin:
            values.append(None)
            continue
        if reset_at is not None and i == reset_at:
            v = rng.randint(0, 2)
        elif i == begin:
            v = start
        else:
            v += rng.randint(0, inc_max)
        values.append(v)
    return values


def histogram(rng, base_labels, mean_ms, spread, reset_at, outliers=0.0):
    """Cumulative buckets, _sum and _count of observations drawn around mean_ms."""
    bounds = [float(b) if b != "+Inf" else float("inf") for b in BUCKETS]
    counts = [0] * len(bounds)
    total, n = 0.0, 0
    rows = {b: [] for b in BUCKETS}
    sums, cnts = [], []
    for i in range(POINTS):
        if i == reset_at:
            counts, total, n = [0] * len(bounds), 0.0, 0
        for _ in range(rng.randint(0, 6)):
            obs = round(rng.lognormvariate(mean_ms, spread), 3)
            if rng.random() < outliers:
                obs = 45_000.0  # a PSP call that hung past the last finite bucket
            total = round(total + obs, 3)
            n += 1
            for k, b in enumerate(bounds):
                if obs <= b:
                    counts[k] += 1
        for k, b in enumerate(BUCKETS):
            rows[b].append(counts[k])
        sums.append(total)
        cnts.append(n)
    out = []
    for b in BUCKETS:
        out.append({"labels": {"__name__": "blok_step_duration_ms_bucket", **base_labels, "le": b}, "values": rows[b]})
    out.append({"labels": {"__name__": "blok_step_duration_ms_sum", **base_labels}, "values": sums})
    out.append({"labels": {"__name__": "blok_step_duration_ms_count", **base_labels}, "values": cnts})
    return out


def make_series():
    rng = random.Random(47)
    runs = "blok_workflow_runs_total"
    series = []

    def add(labels, values):
        series.append({"labels": labels, "values": values})

    add({"__name__": runs, "service": "gw", "workflow": "pay", "status": "ok"}, counter(rng, 120, 5, reset_at=60))
    add({"__name__": runs, "service": "gw", "workflow": "pay", "status": "error", "code": "card_declined"},
        counter(rng, 3, 1, reset_at=60))
    refund = counter(rng, 0, 3, begin=10)
    for i in range(40, 45):
        refund[i] = None  # missed scrapes
    add({"__name__": runs, "service": "gw", "workflow": "refund", "status": "ok"}, refund)
    add({"__name__": runs, "service": "billing", "workflow": "invoice", "status": "ok"}, counter(rng, 7, 4))
    add({"__name__": runs, "service": "billing", "workflow": "invoice", "status": "error", "code": "timeout"},
        counter(rng, 0, 1, reset_at=95))
    calls = counter(rng, 50, 4)
    calls[90] = "stale"
    for i in range(91, 100):
        calls[i] = None
    v = 0
    for i in range(100, POINTS):
        v += rng.randint(0, 4)
        calls[i] = v  # the node came back after a restart
    add({"__name__": "blok_node_calls_total", "service": "gw", "node": "psp/charge@1", "status": "ok"}, calls)
    add({"__name__": "blok_http_requests_in_flight", "service": "gw"}, [rng.randint(0, 10) for _ in range(POINTS)])
    add({"__name__": "blok_http_requests_in_flight", "service": "billing"}, [rng.randint(0, 10) for _ in range(POINTS)])
    # A job that stopped reporting without a staleness marker: it fades after the lookback delta.
    add({"__name__": "blok_http_requests_in_flight", "service": "batch"},
        [rng.randint(0, 10) if i < 40 else None for i in range(POINTS)])
    series += histogram(rng, {"service": "gw", "workflow": "pay", "step": "charge", "node": "psp/charge@1"},
                        5.6, 0.9, reset_at=60, outliers=0.01)
    series += histogram(rng, {"service": "gw", "workflow": "pay", "step": "validate", "node": "validate/schema@1"},
                        1.2, 0.8, reset_at=60)
    series += odd_histograms(rng)
    return series


def odd_histograms(rng):
    """Bucket sets Prometheus has rules for: decreasing counts (forced monotonic), two spellings of
    one bound (`1` and `1.0`, coalesced), no `+Inf` bucket (NaN) and bounds at or below zero."""
    out = []
    c = [0, 0, 0, 0, 0]
    rows = [[] for _ in c]
    for i in range(POINTS):
        c[0] += rng.randint(0, 3)
        c[1] = max(c[1], c[0]) + rng.randint(0, 3)
        c[2] = c[1] + rng.randint(0, 2)
        c[3] += rng.randint(0, 1)
        c[4] = c[2] + c[3] + rng.randint(0, 2)
        dip = rng.randint(0, 4) if i % 7 == 3 else 0  # an inconsistent exporter
        for k, v in enumerate([c[0], c[1] - dip, c[2], c[3], c[4]]):
            rows[k].append(v)
    for k, le in enumerate(["0.1", "0.5", "1", "1.0", "+Inf"]):
        out.append({"labels": {"__name__": "blok_legacy_latency_seconds_bucket", "service": "legacy", "le": le},
                    "values": rows[k]})
    for le, base in [("1", 3), ("2", 5)]:
        out.append({"labels": {"__name__": "blok_noinf_bucket", "service": "legacy", "le": le},
                    "values": [base + i for i in range(POINTS)]})
    g = [[], [], [], []]
    for _ in range(POINTS):
        a = rng.randint(0, 5)
        b = a + rng.randint(0, 5)
        cc = b + rng.randint(0, 5)
        d = cc + rng.randint(0, 5)
        for k, v in enumerate([a, b, cc, d]):
            g[k].append(v)
    for k, le in enumerate(["-5", "0", "5", "+Inf"]):
        out.append({"labels": {"__name__": "blok_temperature_delta_bucket", "service": "legacy", "le": le},
                    "values": g[k]})
    return out


def series_literal(labels):
    name = labels["__name__"]
    rest = ",".join(f'{k}={json.dumps(v)}' for k, v in labels.items() if k != "__name__")
    return f"{name}{{{rest}}}"


def values_literal(values):
    return " ".join("_" if v is None else ("stale" if v == "stale" else repr(v)) for v in values)


def write_rules_test(series, path):
    lines = ["rule_files: []", "evaluation_interval: 1m", "tests:", "  - interval: 15s", "    input_series:"]
    for s in series:
        lines.append(f"      - series: {json.dumps(series_literal(s['labels']))}")
        lines.append(f"        values: {json.dumps(values_literal(s['values']))}")
    lines.append("    promql_expr_test:")
    for q in QUERIES:
        for t in EVAL_MS:
            lines.append(f"      - expr: {json.dumps(q)}")
            lines.append(f"        eval_time: {t}ms")
            lines.append("        exp_samples: [{labels: '{never_matches=\"1\"}', value: 0}]")
    with open(path, "w") as f:
        f.write("\n".join(lines) + "\n")


def parse_duration_ms(text):
    units = {"y": 365 * 86_400_000, "w": 7 * 86_400_000, "d": 86_400_000, "h": 3_600_000, "m": 60_000, "s": 1000, "ms": 1}
    return sum(int(n) * units[u] for n, u in re.findall(r"(\d+)(ms|y|w|d|h|m|s)", text))


def parse_go_string(s, i):
    assert s[i] == '"'
    out, i = [], i + 1
    while s[i] != '"':
        if s[i] == "\\":
            out.append({"n": "\n", "t": "\t", "\\": "\\", '"': '"'}[s[i + 1]])
            i += 2
        else:
            out.append(s[i])
            i += 1
    return "".join(out), i + 1


def parse_samples(text):
    """`{a="1", b="2"} 3E-01, {} 1E+00` -> [{labels, value}]; `nil` -> []."""
    text = text.strip()
    if text == "nil":
        return []
    out, i = [], 0
    while i < len(text):
        assert text[i] == "{", text[i:]
        i += 1
        labels = {}
        while text[i] != "}":
            eq = text.index("=", i)
            name = text[i:eq].strip()
            value, i = parse_go_string(text, eq + 1)
            labels[name] = value
            if text.startswith(", ", i):
                i += 2
        i += 2  # "} "
        end = text.find(", {", i)
        end = len(text) if end < 0 else end
        out.append({"labels": labels, "value": text[i:end].strip()})
        i = end + 2 if end < len(text) else end
    return out


def run_promtool(promtool, path):
    proc = subprocess.run([promtool, "test", "rules", path], capture_output=True, text=True)
    text = proc.stdout + proc.stderr
    pattern = re.compile(r'expr: (".*?"), time: (\S+),\n\s+exp: .*\n\s+got: (.*)\n')
    found = {}
    for m in pattern.finditer(text):
        found[(json.loads(m.group(1)), parse_duration_ms(m.group(2)))] = parse_samples(m.group(3))
    expected = len(QUERIES) * len(EVAL_MS)
    if len(found) != expected:
        sys.exit(f"promtool answered {len(found)} of {expected} evaluations:\n{text[:4000]}")
    return found


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--promtool", default="promtool")
    args = ap.parse_args()
    version = subprocess.run([args.promtool, "--version"], capture_output=True, text=True).stdout.splitlines()[0]
    series = make_series()
    with tempfile.TemporaryDirectory() as tmp:
        path = os.path.join(tmp, "parity.yml")
        write_rules_test(series, path)
        found = run_promtool(args.promtool, path)
    cases = [
        {"expr": q, "eval_ms": t, "samples": found[(q, t)]}
        for q in QUERIES
        for t in EVAL_MS
    ]
    os.makedirs(FIXTURES, exist_ok=True)
    with open(os.path.join(FIXTURES, "parity_series.json"), "w") as f:
        json.dump({"interval_ms": INTERVAL_MS, "series": series}, f, indent=None, separators=(",", ":"))
        f.write("\n")
    with open(os.path.join(FIXTURES, "parity_expected.json"), "w") as f:
        head = {"generated_by": version, "range_step_ms": RANGE_STEP_MS, "range_end_ms": 1_800_000}
        f.write(json.dumps(head)[:-1] + ', "cases": [\n')
        f.write(",\n".join(json.dumps(c, separators=(",", ":")) for c in cases))
        f.write("\n]}\n")
    print(f"{len(cases)} evaluations from {version}")


if __name__ == "__main__":
    main()
