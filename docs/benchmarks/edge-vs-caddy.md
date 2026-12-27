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

## Results on 3.0.0-beta.43, 2026-12-27

A 4-vCPU cloud container (Xeon 2.30 GHz), Caddy 2.11.9, two runs of 6 s a case for each:

| Case | Caddy rps | Caddy p99 (ms) | Edge rps | Edge p99 (ms) | rps edge/Caddy |
|---|---|---|---|---|---|
| static h1 | 36,413 to 37,257 | 5.8 to 6.0 | 55,715 to 56,914 | 1.7 | 1.53 |
| static h2 | 16,938 to 19,060 | 28 to 33 | 45,595 to 47,899 | 8.7 to 9.2 | 2.60 |
| proxied h1 | 23,821 to 24,991 | 7.5 to 7.9 | 75,819 to 76,767 | 2.3 to 2.4 | 3.13 |
| proxied h2 | 13,853 to 15,090 | 30 to 34 | 78,243 to 78,430 | 7.2 to 7.5 | 5.41 |

The edge passes in all four cases. Compare ratios, not rates, with the runs below: the machine is another. Only the small static
file and the 13-byte answer were timed; with large files the network is the limit before either server is.

## Results

**The edge passes in all four cases** (2026-12-21): 1.0 to 3.1 times Caddy's requests per second,
and a p99 between 0.24 and 0.42 of Caddy's.

Caddy v2.11.9 (official release binary), `blokctl` 3.0.0-beta.11 built with `--release` from the
change that brought compression and ranges to the edge (CLOUD-47), oha 1.17.0, a 4-vCPU cloud
container (Intel Xeon 2.30 GHz) with nothing else building on it. Compression is on for both and
unused, as oha accepts no encoding. The load average it shows, 3 to 5, is the bench's own.

First run, Caddy then the edge:

| Case | Caddy rps | Caddy p50 (ms) | Caddy p99 (ms) | Edge rps | Edge p50 (ms) | Edge p99 (ms) | rps edge/caddy | p99 edge/caddy | Bar |
|---|---|---|---|---|---|---|---|---|---|
| static h1 | 27788 | 1.356 | 8.278 | 34924 | 1.370 | 3.005 | 1.26 | 0.36 | pass |
| static h2 | 15155 | 12.224 | 37.797 | 31514 | 6.265 | 14.125 | 2.08 | 0.37 | pass |
| proxied h1 | 18685 | 2.075 | 10.699 | 43177 | 1.053 | 3.409 | 2.31 | 0.32 | pass |
| proxied h2 | 12696 | 14.830 | 38.621 | 39053 | 4.855 | 10.639 | 3.08 | 0.28 | pass |

Second run, the edge then Caddy, to rule out the order:

| Case | Caddy rps | Caddy p50 (ms) | Caddy p99 (ms) | Edge rps | Edge p50 (ms) | Edge p99 (ms) | rps edge/caddy | p99 edge/caddy | Bar |
|---|---|---|---|---|---|---|---|---|---|
| static h1 | 30544 | 1.235 | 7.477 | 31398 | 1.546 | 3.157 | 1.03 | 0.42 | pass |
| static h2 | 12025 | 15.955 | 47.325 | 32539 | 5.949 | 14.395 | 2.71 | 0.30 | pass |
| proxied h1 | 18645 | 2.100 | 10.017 | 46967 | 0.937 | 3.336 | 2.52 | 0.33 | pass |
| proxied h2 | 11460 | 16.190 | 46.047 | 35090 | 5.490 | 10.971 | 3.06 | 0.24 | pass |

What to read into it:

- The target has two cores and the load generator the other two, so these are ratios on a small
  machine, not the most either can serve.
- HTTP/1.1 static is where the edge gains least, and its p50 there is slightly worse than Caddy's: each
  file is looked up and read on the blocking pool, once per request. The edge keeps no file cache.
- HTTP/2 has 200 requests in flight (50 connections × 4 streams) against 50 on HTTP/1.1, so its p50
  grows with the queue. Compare the edge with Caddy case by case, never HTTP/2 with HTTP/1.1.
- An earlier measurement of Caddy alone, on a machine that was also compiling, gave 5,171 to 26,569
  requests per second for the same cases: run the bench on a quiet machine.
