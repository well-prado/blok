-- @blok/webhooks tables (ADR 0044). IF NOT EXISTS: an app whose 2.x handler already created
-- them keeps its rows. A later schema change is a new migration, never an edit of this one.
CREATE TABLE IF NOT EXISTS blok_webhook_deliveries (
  id TEXT PRIMARY KEY,
  url TEXT NOT NULL,
  event TEXT NOT NULL,
  status BIGINT NOT NULL,
  created_at TEXT NOT NULL
);
