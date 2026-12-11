-- UAE Excise Tax (docs/EXCISE.md): the company's excise profile, digital tax stamp records, and excise
-- returns in the filings workflow. Profile, stamp ranges and override reasons are encrypted with the
-- company key; plaintext columns hold only ids, the record kind and timestamps. Item excise data, the
-- designated-zone flag of locations and the excise event of stock movements live in the existing
-- encrypted `data` columns, so nothing existing changes.

ALTER TABLE filings DROP CONSTRAINT IF EXISTS filings_kind_check;
ALTER TABLE filings ADD CONSTRAINT filings_kind_check CHECK (kind IN ('vat', 'ct', 'excise'));

CREATE TABLE excise_settings (
    company_id UUID PRIMARY KEY REFERENCES companies(id) ON DELETE CASCADE,
    data BYTEA NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Stamp ranges applied to a batch (a receipt or production) and owner/admin overrides of the stamp rule.
CREATE TABLE excise_stamps (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('range', 'override')),
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX excise_stamps_company_idx ON excise_stamps(company_id, created_at DESC);
