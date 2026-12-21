CREATE TABLE orders (
  id TEXT PRIMARY KEY,
  amount INTEGER NOT NULL,
  status TEXT NOT NULL,
  charge_id TEXT
);
CREATE TABLE receipts (
  order_id TEXT PRIMARY KEY,
  text TEXT NOT NULL
);
CREATE TABLE ticks (
  id TEXT PRIMARY KEY,
  orders INTEGER NOT NULL
);
