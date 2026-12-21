# BLOK edge against Caddy (CLOUD-48)

Plan P1-9 sets a bar for BLOK's own edge (`blokctl edge`, ADR 0021) before it replaces Caddy in
front of BLOK Cloud apps: on the same machine, with the same TLS settings, the edge must reach
**at least 70% of Caddy's requests per second** and keep a **p99 latency at most 1.5 times
Caddy's**, for static files and for proxied responses, over HTTP/1.1 and HTTP/2.

The feature side (does the edge do what Caddy does?) is the parity suite in
[`tests/edge_parity/`](../../tests/edge_parity/README.md) (CLOUD-47). This page is about speed only.

## How it runs

```sh
tests/edge_parity/fetch-tools.sh                          # caddy 2.11.9 and oha 1.17.0, digests pinned
export PATH="$HOME/.cache/blok-edge-tools/bin:$PATH"
BLOKCTL=target/release/blokctl scripts/bench/edge-vs-caddy.sh both
```

`scripts/bench/edge-vs-caddy.sh caddy|edge|both` measures one target or both. Each run writes
`$BENCH_OUT/<target>.tsv` (default `/tmp/blok-edge-bench`), and the table at the end compares
whatever is there. Run `both` for numbers you publish: the two targets then share the same minutes
of the machine. The script exits 1 when the edge was measured and misses the bar in any case.

- **Same configuration.** Both targets are started by the parity suite's adapters
  (`tests/edge_parity/targets/caddy.sh` and `edge.sh`) from the same scenario: the same four
  hosts, the same upstream binary (`tests/edge_parity/lib/upstream.go`, Go `net/http`), the same
  static directory.
- **Same TLS.** One ECDSA P-256 certificate, made by the script with `openssl` and signed by a
  throwaway CA, is given to both as files. Both negotiate TLS 1.3 with ALPN `h2`/`http/1.1`.
  Handshakes are amortized: oha keeps its connections open.
- **Cases.** `static`: a 4 KiB file. `proxied`: a 13-byte response from the upstream through
  the proxy. Each over HTTP/1.1 (`--http-version 1.1`) and HTTP/2 (`--http2`). oha sends no
  `Accept-Encoding` (`--disable-compression`), so neither target compresses.
- **Load.** oha, closed loop: 50 connections (`BENCH_CONNECTIONS`), 4 streams per connection on
  HTTP/2 (`BENCH_H2_PARALLEL`), 3 s of warm-up then 10 s measured per case (`BENCH_WARMUP`,
  `BENCH_DURATION`). A case counts only when every request answered 200.
- **CPU split.** With `taskset`, the target runs on CPUs 0-1 and oha with the upstream on CPUs
  2-3 (`BENCH_TARGET_CPUS`, `BENCH_CLIENT_CPUS`; set both empty to not pin), so the target under
  test gets the same two cores in every run and does not fight the load generator for them.

## Results

### Caddy alone, 2026-12-21

Caddy v2.11.9 (official release binary), oha 1.17.0, a 4-vCPU cloud container (Intel Xeon
2.10 GHz). Two other agents were compiling Rust on the same machine at the time, so the load
average went from 1 to 5 during the runs: these numbers are noisy and only show the order of
magnitude. Two full runs, one minute apart:

| Case | Caddy rps | Caddy p50 (ms) | Caddy p99 (ms) |
|---|---|---|---|
| static h1 | 16,720 to 26,569 | 1.5 to 1.8 | 7.9 to 18.1 |
| static h2 | 9,060 to 10,725 | 15.4 to 16.6 | 71.9 to 94.5 |
| proxied h1 | 8,063 to 9,310 | 3.8 to 4.4 | 23.4 to 25.9 |
| proxied h2 | 5,171 to 7,220 | 24.9 to 36.0 | 73.9 to 93.6 |

HTTP/2 is slower than HTTP/1.1 here for both cases because 50 connections × 4 streams put 200
requests in flight on the same two cores, against 50 on HTTP/1.1: the p50 grows with the queue.
Compare the edge against Caddy case by case, never HTTP/2 against HTTP/1.1.

### Edge against Caddy

_To fill in with `scripts/bench/edge-vs-caddy.sh both` once `blokctl edge` lands, on a quiet
machine (no build running), pasting the script's table:_

| Case | Caddy rps | Caddy p50 (ms) | Caddy p99 (ms) | Edge rps | Edge p50 (ms) | Edge p99 (ms) | rps edge/caddy | p99 edge/caddy | Bar |
|---|---|---|---|---|---|---|---|---|---|
| static h1 | | | | | | | | | |
| static h2 | | | | | | | | | |
| proxied h1 | | | | | | | | | |
| proxied h2 | | | | | | | | | |

Bar: edge rps ≥ 0.70 × Caddy and edge p99 ≤ 1.5 × Caddy in every case.
