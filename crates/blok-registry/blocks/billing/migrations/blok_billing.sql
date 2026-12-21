-- @blok/billing tables (ADR 0042). IF NOT EXISTS: an app whose 2.x handler already created
-- them keeps its rows. A later schema change is a new migration, never an edit of this one.
CREATE TABLE IF NOT EXISTS blok_invoices (
  id TEXT PRIMARY KEY,
  amount_cents BIGINT NOT NULL,
  currency TEXT NOT NULL,
  status TEXT NOT NULL,
  adapter TEXT NOT NULL,
  created_at TEXT NOT NULL
);
