# Vendored crates

Third-party crates BLOK patches in place through `[patch.crates-io]` in the workspace
`Cargo.toml`. Each is the published release, unchanged except for the lines marked
`BLOK patch`. Drop a crate here (and its `[patch]` entry) once its upstream release carries the fix.

| Crate | Version | Why |
|---|---|---|
| `sqlx-sqlite` | 0.9.1 (MIT OR Apache-2.0) | `src/any.rs`: the `Any` driver refused SQLite columns declared `BOOLEAN`, `DATE`, `TIME`, `DATETIME` or `TIMESTAMP` (and `NUMERIC`-typed ones), failing the row after the statement ran (BLOK-71). They map to `Bool`, `Text` and `Double`, and each value is still read by the type it holds. |

To move to a newer release: copy it from `~/.cargo/registry/src/*/sqlx-sqlite-<version>/` (without
`.cargo-ok`, `.cargo_vcs_info.json`, `Cargo.lock`, `Cargo.toml.orig`), reapply the `BLOK patch`
lines, and bump the workspace `sqlx` version with it.
