-- @blok/notifications 4.0.0 (ADR 0042): notifications per user and type, per-channel deliveries,
-- preferences and the in-app inbox. Only new tables: blok_notifications (3.x, written by
-- notifications/dispatch@1) keeps every row. A later schema change is a new migration.
--
-- One row per notification sent with notifications/send@1. in_app = 1 puts it in the user's inbox
-- (notifications/inbox@1); read_at is when the user marked it read.
CREATE TABLE IF NOT EXISTS blok_notification_messages (
  id TEXT PRIMARY KEY,
  user_id TEXT NOT NULL,
  type TEXT NOT NULL,
  title TEXT NOT NULL,
  body TEXT NOT NULL,
  data_json TEXT NOT NULL DEFAULT '{}',
  in_app INTEGER NOT NULL DEFAULT 0,
  read_at TEXT,
  idempotency_key TEXT UNIQUE,
  created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS blok_notification_messages_inbox
  ON blok_notification_messages (user_id, in_app, created_at, id);

-- What send@1 decided for each channel of a notification: delivered (in_app), pending (handed to
-- workflows/notifications/deliver-<channel>@1), opted_out, no_address or not_requested; the app's
-- send step moves a pending one to sent or failed (notifications/record-delivery@1).
CREATE TABLE IF NOT EXISTS blok_notification_deliveries (
  id TEXT PRIMARY KEY,
  notification_id TEXT NOT NULL,
  channel TEXT NOT NULL,
  status TEXT NOT NULL,
  address TEXT,
  provider_id TEXT,
  error TEXT,
  attempts INTEGER NOT NULL DEFAULT 0,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  UNIQUE (notification_id, channel)
);

-- Opt-in / opt-out per user, notification type and channel. user_id '*' holds the app's defaults,
-- type '*' a choice for every type. The most specific row wins: (user, type), (user, '*'),
-- ('*', type), ('*', '*'), then the block's own default (in_app and email on, sms, push, chat off).
CREATE TABLE IF NOT EXISTS blok_notification_preferences (
  user_id TEXT NOT NULL,
  type TEXT NOT NULL,
  channel TEXT NOT NULL,
  enabled INTEGER NOT NULL,
  updated_at TEXT NOT NULL,
  PRIMARY KEY (user_id, type, channel)
);
