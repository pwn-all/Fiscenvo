-- REST hook subscriptions for Zapier and Make (docs/ZAPIER-MAKE.md) are webhook endpoints owned by the
-- API token that created them. Revoking the token, or cutting it off this company (member removed, AI
-- switched off), deletes its grant row and with it the subscriptions. Endpoints made in Settings keep
-- token_id NULL, which the foreign key does not check.
ALTER TABLE webhook_endpoints ADD COLUMN token_id UUID;
ALTER TABLE webhook_endpoints ADD CONSTRAINT webhook_endpoints_token_fk
    FOREIGN KEY (token_id, company_id) REFERENCES token_company_keys (token_id, company_id) ON DELETE CASCADE;
