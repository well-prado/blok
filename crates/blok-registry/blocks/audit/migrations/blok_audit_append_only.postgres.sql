-- @blok/audit 1.1.0, Postgres only: the role that runs the app (the table's owner) and every other
-- role lose UPDATE, DELETE and TRUNCATE on the audit events, so an event, once appended, changes
-- only by someone who grants them back first. A superuser bypasses privileges: run the app as a
-- role of its own, and send seals out of the database (audit/ship@1) for what a superuser could do.
REVOKE UPDATE, DELETE, TRUNCATE ON blok_audit_events FROM PUBLIC;
REVOKE UPDATE, DELETE, TRUNCATE ON blok_audit_events FROM CURRENT_USER;
