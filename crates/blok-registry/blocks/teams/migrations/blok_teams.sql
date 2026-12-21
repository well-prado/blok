-- @blok/teams tables (ADR 0042). IF NOT EXISTS: an app whose 2.x handler already created
-- them keeps its rows. A later schema change is a new migration, never an edit of this one.
CREATE TABLE IF NOT EXISTS blok_teams (
  id TEXT PRIMARY KEY,
  slug TEXT NOT NULL UNIQUE,
  name TEXT NOT NULL,
  owner_id TEXT NOT NULL,
  created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS blok_team_members (
  team_id TEXT NOT NULL,
  user_id TEXT NOT NULL,
  role TEXT NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY (team_id, user_id)
);
