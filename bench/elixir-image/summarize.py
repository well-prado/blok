#!/usr/bin/env python3
"""Turns bench.py's JSON lines into a Markdown table: median over rounds (min-max beside it).

Usage: summarize.py results.jsonl
"""
import json
import statistics
import sys
from collections import defaultdict

COLUMNS = [
    ("idle container CPU ms/s", lambda r: r["idle"]["cpu_ms_per_s"]["container"]),
    ("idle BEAM CPU ms/s", lambda r: r["idle"]["cpu_ms_per_s"].get("beam.smp", 0)),
    ("BEAM PSS MiB (procs)", lambda r: r["idle"]["procs"]["beam.smp"]["pss_mib"]),
    ("Elixir req/s", lambda r: r["elixir"]["rps"]),
    ("p50 / p99 ms", lambda r: (r["elixir"]["p50_ms"], r["elixir"]["p99_ms"])),
    ("BEAM CPU ms / 1k req", lambda r: r["elixir"]["cpu_ms"].get("beam.smp", 0) * 1000 / r.get("requests", 6000)),
    ("container CPU ms / 1k req", lambda r: r["elixir"]["cpu_ms"]["container"] * 1000 / r.get("requests", 6000)),
    ("mixed: Elixir req/s", lambda r: r["mixed"]["elixir"]),
    ("mixed: Node.js req/s", lambda r: r["mixed"]["nodejs"]),
    ("idle after load: container ms/s", lambda r: r["after"]["cpu_ms_per_s"]["container"]),
]


def cell(values):
    if isinstance(values[0], tuple):
        return " / ".join(cell([v[i] for v in values]) for i in range(len(values[0])))
    med = statistics.median(values)
    fmt = (lambda v: f"{v:.0f}") if med >= 100 else (lambda v: f"{v:.1f}")
    if len(values) == 1 or min(values) == max(values):
        return fmt(med)
    return f"{fmt(med)} ({fmt(min(values))}-{fmt(max(values))})"


def main():
    groups = defaultdict(list)
    for line in open(sys.argv[1]):
        if line.startswith("{"):
            row = json.loads(line)
            groups[(row["image"], row.get("cpus", 2), row["variant"])].append(row)
    print("| image | CPUs | variant | n | " + " | ".join(name for name, _ in COLUMNS) + " |")
    print("|" + "---|" * (len(COLUMNS) + 4))
    for (image, cpus, variant), rows in sorted(groups.items()):
        procs = rows[0]["idle"]["procs"]["beam.smp"]["n"]
        cells = [cell([get(r) for r in rows]) for _, get in COLUMNS]
        cells[2] += f" ({procs:.0f})"
        print(f"| {image} | {cpus} | {variant} | {len(rows)} | " + " | ".join(cells) + " |")


if __name__ == "__main__":
    main()
