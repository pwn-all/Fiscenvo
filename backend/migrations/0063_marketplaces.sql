-- Marketplace settlements (docs/MARKETPLACES.md): noon, Amazon.ae and other marketplace settlement reports
-- booked as summary sales documents, fee expenses and payouts through 1160 Marketplace clearing.
-- Everything about a settlement is encrypted with the company key; plaintext columns hold only ids, the
-- import status and a salted fingerprint of the report (its salt lives in the encrypted settings), so
-- the same report is booked once. New tables only: nothing existing changes.

CREATE TABLE marketplace_settings (
    company_id UUID PRIMARY KEY REFERENCES companies(id) ON DELETE CASCADE,
    data BYTEA NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE marketplace_settlements (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    fingerprint BYTEA NOT NULL,
    -- 'importing' until every document is booked; an interrupted import resumes from its saved steps.
    status TEXT NOT NULL DEFAULT 'importing' CHECK (status IN ('importing', 'booked')),
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (company_id, fingerprint)
);
CREATE INDEX marketplace_settlements_company_idx ON marketplace_settlements(company_id, created_at DESC);
