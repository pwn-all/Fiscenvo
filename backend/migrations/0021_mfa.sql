-- Mandatory multi-factor authentication (docs/SECURITY-MODEL.md, "Multi-factor authentication").
-- A session reaches company data only once a second factor was proven (TOTP code, passkey) or a first
-- one enrolled. Sessions created before this migration were not checked against these rules, so they
-- are ended: everyone signs in again, and accounts without a factor prove their email before enrolling.
ALTER TABLE sessions ADD COLUMN mfa boolean NOT NULL DEFAULT false;
DELETE FROM sessions;

-- One-time codes emailed for account recovery and for accounts that hold company keys but no second
-- factor yet. Only a hash is stored; a code expires after 10 minutes or 5 wrong attempts.
CREATE TABLE email_codes (
    user_id    uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    purpose    text NOT NULL CHECK (purpose IN ('recover', 'enrol')),
    code_hash  bytea NOT NULL,
    attempts   integer NOT NULL DEFAULT 0,
    expires_at timestamptz NOT NULL,
    PRIMARY KEY (user_id, purpose)
);
