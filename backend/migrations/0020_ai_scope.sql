-- AI is switched on per company by an owner or admin, who accepts responsibility for it (see
-- docs/INTEGRATIONS.md). Off by default, also for existing companies: someone must decide again.
ALTER TABLE companies
    ADD COLUMN ai_enabled BOOLEAN NOT NULL DEFAULT false,
    ADD COLUMN ai_enabled_by UUID REFERENCES users(id) ON DELETE SET NULL,
    ADD COLUMN ai_enabled_at TIMESTAMPTZ,
    ADD COLUMN ai_consent_version INT;

-- API tokens and OAuth grants used to wrap the member's own private key, which opens every company
-- the member belongs to. A token now has a key pair of its own and receives the key of each company
-- it was granted (where AI is on), so it can never open another one. Old tokens cannot be converted:
-- they are revoked, and AI connectors must be connected again.
DELETE FROM api_tokens;
ALTER TABLE api_tokens RENAME COLUMN wrapped_user_secret TO wrapped_secret_key;
ALTER TABLE api_tokens ADD COLUMN public_key BYTEA NOT NULL;
ALTER TABLE oauth_refresh_tokens RENAME COLUMN wrapped_user_secret TO wrapped_secret_key;

-- The company key sealed to a token's public key, one row per granted company. Re-sealed on key
-- rotation like a member's; deleted when AI is turned off or the member leaves.
CREATE TABLE token_company_keys (
    token_id UUID NOT NULL REFERENCES api_tokens(id) ON DELETE CASCADE,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    sealed_dek BYTEA NOT NULL,
    PRIMARY KEY (token_id, company_id)
);
CREATE INDEX token_company_keys_company_idx ON token_company_keys(company_id);
