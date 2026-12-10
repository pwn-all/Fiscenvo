-- Double-entry ledger. Postings are derived from documents at read time; only what the documents do
-- not carry is stored: settings (chart of accounts, basis), manual journals and the fixed asset register.
CREATE TABLE ledger_settings (
    company_id UUID PRIMARY KEY REFERENCES companies(id) ON DELETE CASCADE,
    data       BYTEA NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Journals are never deleted, only reversed by another journal.
CREATE TABLE journals (
    id         UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    data       BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX journals_company_idx ON journals(company_id, created_at);

-- A row with expense_id only overlays a capitalised expense (residual value, disposal, name).
CREATE TABLE fixed_assets (
    id         UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    expense_id UUID,
    data       BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX fixed_assets_company_idx ON fixed_assets(company_id, created_at);
CREATE UNIQUE INDEX fixed_assets_expense_idx ON fixed_assets(company_id, expense_id) WHERE expense_id IS NOT NULL;
