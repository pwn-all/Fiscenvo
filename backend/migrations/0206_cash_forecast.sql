-- The cash-flow forecast's own entries (B152, docs/REPORTS.md "Cash-flow forecast"): what-if items (an expected
-- receipt or payment, optionally in a named scenario) and expected dates moved for open invoices and bills; and its
-- settings (the low-balance alert). Sealed with the company key; nothing here posts to the books.

CREATE TABLE forecast_items (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies (id) ON DELETE CASCADE,
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX forecast_items_company ON forecast_items (company_id);

CREATE TABLE forecast_settings (
    company_id UUID PRIMARY KEY REFERENCES companies (id) ON DELETE CASCADE,
    data BYTEA NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
