-- Status webhooks of the e-invoicing provider (Flick, A-Cube) applied at once (docs/E-INVOICING.md "Checks"). A
-- webhook only says which document changed; the server then asks the provider, which needs the company key. An
-- owner grants it like the Stripe pay page (stripe_grants): a token of kind `plugin` with the company key sealed to
-- it, its secret wrapped under PLUGIN_KEY. Only the webhook's check of the document it names opens it. Deleting the
-- token (revoking, another provider, a replaced PLUGIN_KEY) deletes the row.
CREATE TABLE einvoice_grants (
    company_id     UUID PRIMARY KEY REFERENCES companies(id) ON DELETE CASCADE,
    token_id       UUID NOT NULL REFERENCES api_tokens(id) ON DELETE CASCADE,
    wrapped_secret BYTEA NOT NULL,
    key_fp         BYTEA NOT NULL,
    -- Flick's signing secret or A-Cube's token, encrypted under HKDF(PLUGIN_KEY, company id): checked before the
    -- company is opened. NULL until the owner pastes it.
    webhook_secret BYTEA,
    created_at     TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Events already taken (both providers deliver at least once and repeat an event's id); kept 30 days.
CREATE TABLE einvoice_webhook_events (
    company_id  UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    event_id    TEXT NOT NULL,
    received_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (company_id, event_id)
);
CREATE INDEX einvoice_webhook_events_age ON einvoice_webhook_events (received_at);

-- Which document a webhook names: SHA-256 of the provider's reference held in the sealed document (`asp_ref`: Flick's
-- document id, A-Cube's uuid). Existing rows fill in the next time their e-invoice state is recorded or checked.
ALTER TABLE invoices ADD COLUMN einvoice_ref_hash BYTEA;
CREATE INDEX invoices_einvoice_ref ON invoices (company_id, einvoice_ref_hash) WHERE einvoice_ref_hash IS NOT NULL;
