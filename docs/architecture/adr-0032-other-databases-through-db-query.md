# ADR 0032: Other databases go through `db/query@1` and `db/write@1`

- Status: Accepted
- Date: 2026-12-17
- Scope: `blok-engine` (`nodes/query.rs`, `nodes/write.rs`, `layers.rs`, `ports.rs`),
  `blok-domain` (`checker.rs`), `blok-store-sql` (`external.rs`, `store.rs`), `blok-cli`
- Extends: ADR 0020 (the project database is the host's, not a handler's)

## Context

ADR 0020 keeps the database URL in the server: a handler sends statements and the host runs
them on its pool. That covers the project's own database. Apps also read and write databases
they do not own: a legacy ERP, a reporting replica, a partner's warehouse. Without a path for
them, a handler opens a driver with a URL from a connection, which ADR 0020 refused for the
project database for good reasons (13 languages without drivers, a pool per worker, the
password inside every worker).

## Decision

`db/query@1` and `db/write@1` take an optional connection `db` (provider `sql`, field `url`).
A step that binds it runs its named query on that database:

```json
{ "name": "stock", "node": "db/query@1", "connect": { "db": "warehouse" },
  "inputs": { "query": "erp/stock", "params": { "min": 1 } } }
```

```bash
blokctl connection add sql --name warehouse --field url=postgres://reader:...@erp/erp
```

- The host keeps one pool per URL (5 connections), opened on first use
  (`blok_store_sql::ExternalDatabases`, behind the engine port `ExternalSql`).
- That database never gets BLOK's tables: it is opened without `migrate()`.
- `db/query@1` runs there in a read-only transaction, as it does on the project database.
- Rows decode as on the project database (`timestamptz` as ISO text, `jsonb` as JSON).
- A step that binds a connection that does not exist fails with `missing_connection`, even
  though the connection is optional: otherwise a typo would read the project's database.
- `blokctl check` refuses such a step inside a `transaction` block: the block's transaction is
  on the project database and cannot hold another one.

## Not now

- **MySQL.** sqlx's `Any` driver refuses MySQL `TINYINT(1)`, `DECIMAL`, `DATETIME` and `JSON`
  columns, so MySQL needs its own decode path, `?` placeholders and a server to prove it on.
  `ExternalDatabases` answers `sql_url_unsupported` for `mysql://` until then.
- **Per-database pool size** and a pool that closes when idle: one URL per connection keeps 5.
- **`ctx.sql` on another database from a handler**: a node that needs it calls `db/query@1` in
  a step instead.

## Consequences

- Apps reach a database they do not own with no handler, no driver and no password in a worker.
- The project's `queries/*.sql` hold the queries for every database; the step chooses where each
  runs, and the connection's `url` differs per environment (`.blok/connections.secret.json` in
  dev, `BLOK_CONN_WAREHOUSE__URL` or `BLOK_CONNECTIONS_JSON` in prod).
