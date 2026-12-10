-- Email verification and passkeys.

ALTER TABLE users ADD COLUMN email_verified_at TIMESTAMPTZ;
-- Accounts created before verification existed are trusted as they are.
UPDATE users SET email_verified_at = created_at;

CREATE TABLE email_verifications (
    token_hash BYTEA PRIMARY KEY,
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    expires_at TIMESTAMPTZ NOT NULL
);
CREATE INDEX email_verifications_user_idx ON email_verifications(user_id);

-- One WebAuthn credential. `wrapped_secret` is the user's X25519 secret encrypted with a key derived
-- from the authenticator's PRF output, which the server never stores: a database dump cannot unwrap it.
-- (Not company-key data, so it is not part of company key rotation.)
CREATE TABLE passkeys (
    id UUID PRIMARY KEY,
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    credential_id BYTEA NOT NULL UNIQUE,
    cose_key BYTEA NOT NULL,
    alg INTEGER NOT NULL,
    sign_count BIGINT NOT NULL DEFAULT 0,
    wrapped_secret BYTEA NOT NULL,
    name TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_used_at TIMESTAMPTZ
);
CREATE INDEX passkeys_user_idx ON passkeys(user_id);

-- Single-use ceremony challenges (5 minutes). `user_id` is set for registration, NULL for sign-in.
CREATE TABLE webauthn_challenges (
    challenge_hash BYTEA PRIMARY KEY,
    kind TEXT NOT NULL,
    user_id UUID REFERENCES users(id) ON DELETE CASCADE,
    expires_at TIMESTAMPTZ NOT NULL
);
