-- @blok/audit 1.1.0: seals sent out of the database (audit/ship@1). A seal is sent until its store
-- takes it; sent_at records when, send_error the last refusal. Both NULL: never tried.
ALTER TABLE blok_audit_seals ADD COLUMN sent_at TEXT;
ALTER TABLE blok_audit_seals ADD COLUMN send_error TEXT;
CREATE INDEX IF NOT EXISTS blok_audit_seals_unsent ON blok_audit_seals (sent_at, sealed_at);
