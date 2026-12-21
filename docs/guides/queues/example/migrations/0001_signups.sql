CREATE TABLE signups (
  email TEXT PRIMARY KEY,
  welcomed INTEGER NOT NULL DEFAULT 0,
  message TEXT
);
