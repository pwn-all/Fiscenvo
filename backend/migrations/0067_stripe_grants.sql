-- Stripe on demand (docs/API.md "Online payments"): the invoice carries Fiscenvo's lasting pay link and each
-- click opens a fresh Stripe Checkout Session. The public pay page has no member session, so it opens the
-- company through a token of kind `plugin` (the company key sealed to it) whose secret is wrapped under
-- PLUGIN_KEY, exactly like a payment plugin's background grant. One per company, made when an owner or
-- admin saves Stripe as the provider; deleted (and the company key rotated) when Stripe is switched off.
CREATE TABLE stripe_grants (
    company_id     UUID PRIMARY KEY REFERENCES companies(id) ON DELETE CASCADE,
    token_id       UUID NOT NULL REFERENCES api_tokens(id) ON DELETE CASCADE,
    wrapped_secret BYTEA NOT NULL,
    key_fp         BYTEA NOT NULL,
    created_at     TIMESTAMPTZ NOT NULL DEFAULT now()
);
