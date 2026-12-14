-- Period-end revaluations of foreign-currency balances (docs/FX-RATES.md "Revaluation"): open invoices, bills and
-- foreign-currency bank balances at the closing rate, posted to 7310 and reversed the next day. The date stays in
-- plaintext (period locks, one run a day); the rates are sealed with the company key.
CREATE TABLE fx_revaluations (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    date DATE NOT NULL,
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (company_id, date)
);
