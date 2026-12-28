# Vendored crates

Third-party crates BLOK patches in place through `[patch.crates-io]` in the workspace
`Cargo.toml`. Each is the published release, unchanged except for the lines marked
`BLOK patch`. Drop a crate here (and its `[patch]` entry) once its upstream release carries the fix.

| Crate | Version | Why |
|---|---|---|
| `sqlx-sqlite` | 0.9.1 (MIT OR Apache-2.0) | `src/any.rs`: the `Any` driver refused SQLite columns declared `BOOLEAN`, `DATE`, `TIME`, `DATETIME` or `TIMESTAMP` (and `NUMERIC`-typed ones), failing the row after the statement ran (BLOK-71). They map to `Bool`, `Text` and `Double`, and each value is still read by the type it holds. `src/options/`: `attach=none` in the URL sets SQLite's limit of attached databases to zero, so a statement cannot write another file (BLOK-369). `src/connection/worker.rs`: a commit given up on while it ran made the connection ignore the next transaction's rollback, which stayed open (BLOK-694). |
| `sqlx-postgres` | 0.9.1 (MIT OR Apache-2.0) | `src/connection/mod.rs`: returning a connection to the pool cost a round trip to the server on every query (BLOK-257). `ping()` now looks at the socket, and asks the server only when an answer is still owed. `src/connection/answer.rs`, `answer-max` in the URL: a connection to a database somebody else writes drops a value over 1 MB as it arrives and ends a statement whose answers weigh too much (BLOK-598) or did not all come within 20 s (BLOK-732), limits the settings and columns the server tells of, and keeps its notices out of the log (BLOK-733). |

To move to a newer release: copy each from `~/.cargo/registry/src/*/<crate>-<version>/` (without
`.cargo-ok`, `.cargo_vcs_info.json`, `Cargo.lock`, `Cargo.toml.orig`), reapply the `BLOK patch`
lines, and bump the workspace `sqlx` version with it.
