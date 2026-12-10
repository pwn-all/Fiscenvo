-- API tokens, OAuth 2.1 for AI connectors (MCP), and the in-app assistant's autonomy.
-- Tokens are "headless sessions": the user's private key is wrapped under a key derived from the token
-- secret, which only the token holder has. Nothing here is encrypted with a company key.

CREATE TABLE oauth_clients (
    id UUID PRIMARY KEY,
    name TEXT NOT NULL,
    redirect_uris TEXT[] NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE api_tokens (
    id UUID PRIMARY KEY,
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    client_id UUID REFERENCES oauth_clients(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    scope TEXT NOT NULL CHECK (scope IN ('read', 'write', 'full')),
    secret_hash BYTEA NOT NULL,
    wrapped_user_secret BYTEA NOT NULL,
    -- OAuth tokens stay inactive until their authorization code is exchanged.
    active BOOLEAN NOT NULL DEFAULT TRUE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    expires_at TIMESTAMPTZ,
    last_used_at TIMESTAMPTZ,
    last_used_ip TEXT
);
CREATE INDEX api_tokens_company_idx ON api_tokens(company_id, user_id);

CREATE TABLE oauth_codes (
    code_hash BYTEA PRIMARY KEY,
    token_id UUID NOT NULL REFERENCES api_tokens(id) ON DELETE CASCADE,
    client_id UUID NOT NULL REFERENCES oauth_clients(id) ON DELETE CASCADE,
    redirect_uri TEXT NOT NULL,
    code_challenge TEXT NOT NULL,
    -- The access token secret, encrypted under a key derived from the one-time code.
    wrapped_token_secret BYTEA NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL,
    used_at TIMESTAMPTZ
);

ALTER TABLE companies ADD COLUMN ai_autonomy TEXT NOT NULL DEFAULT 'ask'
    CHECK (ai_autonomy IN ('prepare', 'ask', 'auto'));
