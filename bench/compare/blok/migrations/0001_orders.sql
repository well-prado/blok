CREATE TABLE IF NOT EXISTS orders (
  id TEXT PRIMARY KEY,
  customer TEXT NOT NULL,
  amount BIGINT NOT NULL,
  status TEXT NOT NULL DEFAULT 'new',
  charge_id TEXT,
  requested_at_ms BIGINT,
  settled_at_ms BIGINT
);
