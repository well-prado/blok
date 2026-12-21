-- @blok/notifications tables (ADR 0044). IF NOT EXISTS: an app whose 2.x handler already created
-- them keeps its rows. A later schema change is a new migration, never an edit of this one.
CREATE TABLE IF NOT EXISTS blok_notifications (
  id TEXT PRIMARY KEY,
  recipient TEXT NOT NULL,
  message TEXT NOT NULL,
  channel TEXT NOT NULL,
  delivered BIGINT NOT NULL,
  created_at TEXT NOT NULL
);
