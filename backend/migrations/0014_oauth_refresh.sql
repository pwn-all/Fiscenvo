-- OAuth refresh tokens for AI connectors. Access tokens now last an hour; a refresh token renews
-- them and is replaced on every use. Presenting a refresh token that was already used revokes the
-- whole grant (the api_tokens row, and with it every refresh token of the grant).
-- Like an access token, a refresh token wraps the user's private key under a key derived from its
-- own secret, which only the connector holds; the server keeps a hash.

-- The grant's absolute end: after it the user approves the connector again.
ALTER TABLE api_tokens ADD COLUMN refresh_until TIMESTAMPTZ;

CREATE TABLE oauth_refresh_tokens (
    id UUID PRIMARY KEY,
    token_id UUID NOT NULL REFERENCES api_tokens(id) ON DELETE CASCADE,
    secret_hash BYTEA NOT NULL,
    -- Cleared once used; used rows are kept until they expire to detect reuse.
    wrapped_user_secret BYTEA,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    expires_at TIMESTAMPTZ NOT NULL,
    used_at TIMESTAMPTZ
);
CREATE INDEX oauth_refresh_tokens_token_idx ON oauth_refresh_tokens(token_id);
