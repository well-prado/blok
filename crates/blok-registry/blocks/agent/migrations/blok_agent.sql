-- @blok/agent 1.0.0 (BLOK-419): what an AI agent and a person said, and every tool it asked for.
-- A later schema change is a new migration, never an edit of this one.
--
-- One row per conversation. open_answer: the answer being made, so a second one waits its turn.
-- answers: how many were asked for; it orders the messages. cost_nanos: billionths of the currency
-- the project's prices are in (blok.json ai.prices).
CREATE TABLE IF NOT EXISTS blok_agent_conversations (
  id TEXT PRIMARY KEY,
  agent TEXT NOT NULL,
  owner TEXT,
  open_answer TEXT,
  answers INTEGER NOT NULL DEFAULT 0,
  cost_nanos BIGINT NOT NULL DEFAULT 0,
  input_tokens BIGINT NOT NULL DEFAULT 0,
  output_tokens BIGINT NOT NULL DEFAULT 0,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS blok_agent_conversations_owner ON blok_agent_conversations (owner, updated_at);

-- One row per answer asked for, which is one run. status: open or ended. outcome: answered, blocked,
-- too_many_turns, budget_exceeded or failed. setup_json: the agent as it was when the answer began.
CREATE TABLE IF NOT EXISTS blok_agent_answers (
  id TEXT PRIMARY KEY,
  step_key TEXT UNIQUE,
  run_id TEXT NOT NULL,
  conversation_id TEXT NOT NULL,
  number INTEGER NOT NULL,
  status TEXT NOT NULL,
  outcome TEXT,
  reason TEXT,
  text TEXT NOT NULL DEFAULT '',
  turns INTEGER NOT NULL DEFAULT 0,
  setup_json TEXT NOT NULL,
  created_at TEXT NOT NULL,
  ended_at TEXT
);
CREATE INDEX IF NOT EXISTS blok_agent_answers_of ON blok_agent_answers (conversation_id, number);

-- Every message, in the shape an llm/chat@1 node takes: the agent's memory. seq is the answer's
-- number, the turn and the place in it, so a step that runs again writes the same row.
CREATE TABLE IF NOT EXISTS blok_agent_messages (
  conversation_id TEXT NOT NULL,
  seq BIGINT NOT NULL,
  answer_id TEXT NOT NULL,
  role TEXT NOT NULL,
  text TEXT NOT NULL,
  message_json TEXT NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY (conversation_id, seq)
);

-- The trail: every tool the model asked for, with what, who allowed it and how it ended. status:
-- asked (a person decides), running, refused, done or failed.
CREATE TABLE IF NOT EXISTS blok_agent_calls (
  answer_id TEXT NOT NULL,
  seq BIGINT NOT NULL,
  conversation_id TEXT NOT NULL,
  tool TEXT NOT NULL,
  workflow TEXT,
  input_json TEXT NOT NULL,
  status TEXT NOT NULL,
  decided_by TEXT,
  reason TEXT,
  created_at TEXT NOT NULL,
  ended_at TEXT,
  PRIMARY KEY (answer_id, seq)
);
CREATE INDEX IF NOT EXISTS blok_agent_calls_of ON blok_agent_calls (conversation_id, status);
