-- Inbound supplier e-invoices. Documents delivered to the company inbox without a logged-in user are
-- sealed to the inbox public key (`sealed`), so the server cannot read them at rest; a member's
-- request opens them with the inbox secret (itself encrypted with the company key) and re-encrypts
-- them as `data`.
CREATE TABLE inboxes (
    company_id UUID PRIMARY KEY REFERENCES companies(id) ON DELETE CASCADE,
    public_key BYTEA NOT NULL,
    secret_enc BYTEA NOT NULL,
    token_hash BYTEA NOT NULL UNIQUE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE inbound_invoices (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    source TEXT NOT NULL CHECK (source IN ('upload', 'inbox')),
    status TEXT NOT NULL CHECK (status IN ('received', 'ready', 'invalid', 'converted', 'dismissed')),
    sealed BYTEA,
    data BYTEA,
    expense_id UUID,
    received_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CHECK ((sealed IS NULL) <> (data IS NULL))
);
CREATE INDEX inbound_company_idx ON inbound_invoices(company_id, received_at DESC);
