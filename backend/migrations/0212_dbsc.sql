-- Device Bound Session Credentials (B163; W3C DBSC, Chrome 146 on Windows; docs/SECURITY-MODEL.md "Device-bound
-- sessions"): Chrome binds a full session to a key kept in the device's TPM and keeps a short-lived cookie fresh with
-- signed proofs of it. Only sessions whose browser registered have these columns set; the others work as before.
ALTER TABLE sessions
    ADD COLUMN dbsc_id TEXT UNIQUE,           -- the session identifier Chrome refreshes with
    ADD COLUMN dbsc_key BYTEA,                -- the browser's P-256 public key (SEC1)
    ADD COLUMN dbsc_cookie BYTEA,             -- SHA-256 of the bound cookie's value
    ADD COLUMN dbsc_until TIMESTAMPTZ,        -- when it expires
    ADD COLUMN dbsc_cookie_prev BYTEA,        -- the value before the last refresh, accepted for a minute more
    ADD COLUMN dbsc_prev_until TIMESTAMPTZ;

-- Challenges for a registration (with the authorization token the registration header carried) or a refresh: single
-- use, five minutes, gone with their session.
CREATE TABLE dbsc_challenges (
    hash               BYTEA PRIMARY KEY,     -- SHA-256 of the challenge
    session_hash       BYTEA NOT NULL REFERENCES sessions(id_hash) ON DELETE CASCADE,
    authorization_hash BYTEA,                 -- registration: SHA-256 of the authorization token; refresh: NULL
    expires_at         TIMESTAMPTZ NOT NULL
);
CREATE INDEX dbsc_challenges_expiry_idx ON dbsc_challenges (expires_at);
