-- @blok/audit 1.1.0 (ADR 0044 §4, BLOK-163): append-only audit tables on Postgres. NOT a migration.
--
-- Block migrations run on SQLite (dev, tests) and Postgres alike, and this file is Postgres only, so
-- the block ejects it here, outside migrations/, and never applies it. Use it in one of two ways:
--   * the app runs Postgres everywhere (dev with `blokctl dev --db postgres://..`, tests with
--     `blokctl test --db postgres://..`): copy it to `blokctl migrate new audit_append_only`;
--   * otherwise: run it once against the production database, as the role that owns the tables,
--     from the same place that creates that database (Terraform, a DBA runbook, psql).
--
-- It refuses UPDATE, DELETE and TRUNCATE on the chain and its seals for every role, the owner
-- included, until someone drops the triggers, which takes the owner's DDL rights. The block itself
-- only INSERTs into these two tables (seals with ON CONFLICT DO NOTHING), so it keeps working.
-- blok_audit_anchors is left out: audit/anchor@1 updates its attempts.
--
-- What it does not do: stop the tables' owner. Run `serve` as a role that is not the owner, apply
-- migrations as the owner, and take the rest away from the app's role (replace blok_app):
--   REVOKE UPDATE, DELETE, TRUNCATE ON blok_audit_events, blok_audit_seals FROM blok_app;
--   GRANT SELECT, INSERT ON blok_audit_events, blok_audit_seals TO blok_app;
-- Even then, whoever owns the database can rewrite both tables: only the seals audit/anchor@1 sends
-- out of it (connection "audit-anchor"), compared by audit/verify@1, catch that.

CREATE OR REPLACE FUNCTION blok_audit_refuse_change() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  RAISE EXCEPTION '% is append-only (@blok/audit): % refused', TG_TABLE_NAME, TG_OP
    USING ERRCODE = 'insufficient_privilege';
END;
$$;

DROP TRIGGER IF EXISTS blok_audit_events_append_only ON blok_audit_events;
CREATE TRIGGER blok_audit_events_append_only
  BEFORE UPDATE OR DELETE ON blok_audit_events
  FOR EACH ROW EXECUTE FUNCTION blok_audit_refuse_change();

DROP TRIGGER IF EXISTS blok_audit_events_no_truncate ON blok_audit_events;
CREATE TRIGGER blok_audit_events_no_truncate
  BEFORE TRUNCATE ON blok_audit_events
  FOR EACH STATEMENT EXECUTE FUNCTION blok_audit_refuse_change();

DROP TRIGGER IF EXISTS blok_audit_seals_append_only ON blok_audit_seals;
CREATE TRIGGER blok_audit_seals_append_only
  BEFORE UPDATE OR DELETE ON blok_audit_seals
  FOR EACH ROW EXECUTE FUNCTION blok_audit_refuse_change();

DROP TRIGGER IF EXISTS blok_audit_seals_no_truncate ON blok_audit_seals;
CREATE TRIGGER blok_audit_seals_no_truncate
  BEFORE TRUNCATE ON blok_audit_seals
  FOR EACH STATEMENT EXECUTE FUNCTION blok_audit_refuse_change();
