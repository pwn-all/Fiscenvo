-- State shared by every application instance, so several instances behind a load balancer behave
-- like one: rate-limit counters, the request-signature replay cache and the security-alert outbox.
--
-- The counters and the replay cache are UNLOGGED: they take a write on almost every request, and
-- skipping the WAL keeps that write cheap. After a database crash or a failover to a replica they
-- start empty, which only reopens a rate-limit window and the 5-minute signature window; a replayed
-- request still needs the session cookie and the browser's device signature.

CREATE UNLOGGED TABLE rate_limits (
    key         TEXT PRIMARY KEY,
    hits        INTEGER NOT NULL,
    expires_at  TIMESTAMPTZ NOT NULL
);
CREATE INDEX rate_limits_expiry_idx ON rate_limits (expires_at);

CREATE UNLOGGED TABLE seen_signatures (
    hash        BYTEA PRIMARY KEY,
    expires_at  TIMESTAMPTZ NOT NULL
);
CREATE INDEX seen_signatures_expiry_idx ON seen_signatures (expires_at);

-- Leases for background work that must run once at a time across instances (housekeeping, bank
-- automation per company). A lease holds no connection while the work runs and expires on its own if
-- an instance dies.
CREATE TABLE job_leases (
    key    TEXT PRIMARY KEY,
    until  TIMESTAMPTZ NOT NULL
);

-- Security alerts: audit rows whose action sends an email are flagged when written and claimed by
-- one instance (FOR UPDATE SKIP LOCKED), so each alert is sent once and survives a restart.
ALTER TABLE audit_log ADD COLUMN alert_pending BOOLEAN NOT NULL DEFAULT false;
CREATE INDEX audit_alert_pending_idx ON audit_log (id) WHERE alert_pending;
-- The user's own security events (Settings → Security) and new-device checks at sign-in.
CREATE INDEX audit_user_idx ON audit_log (user_id, id DESC) WHERE user_id IS NOT NULL;
-- Failed sign-ins per email (alert threshold, the account's own events).
CREATE INDEX audit_login_failed_idx ON audit_log ((details->>'email'), created_at) WHERE action = 'user.login_failed';
