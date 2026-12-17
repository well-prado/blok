-- 0003_wiring.sql: applied once, in its own transaction, by `blokctl migrate up` and when
-- `blokctl serve` or `blokctl dev` boots. Once applied it never changes: the next change
-- goes in a new file (`blokctl migrate new <name>`). Runs on SQLite (dev) and Postgres.

-- Block E (panel-v1.md §2, §4): what the deploy job, the clock and the GitHub flow keep.

-- The project's own JWT secret, made once and sealed (lib/seal.ts), unless the user sets
-- BLOK_JWT_SECRET as a secret variable.
ALTER TABLE cloud_projects ADD COLUMN jwt_sealed TEXT;

-- detection_json: what the build read from the commit ({ crons, extensions, ... }); the clock
-- wakes a Hibernate app for the crons of its live deploy. rollback_of: the deploy a rollback
-- returns to (its image and its settings).
ALTER TABLE cloud_deploys ADD COLUMN detection_json TEXT;
ALTER TABLE cloud_deploys ADD COLUMN rollback_of TEXT;

-- The one-time `state` of the GitHub App manifest flow: GET /v1/github/manifest writes it,
-- POST /v1/github/convert spends it.
CREATE TABLE cloud_github_states (
  state TEXT PRIMARY KEY,
  created_at TEXT NOT NULL
);
