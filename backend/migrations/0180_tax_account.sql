-- Settling with the FTA (docs/TAX-FILING.md "FTA account"): what each filed return or voluntary disclosure assessed,
-- payments, penalties the FTA charged, credits and their five-year lapse (Decree-Law 8/2017 Art. 74(2)-(3)), offsets
-- and refunds. Amounts stay in plaintext, like the tax calendar, so the daily reminders run without the company key.
--
-- Voluntary disclosures (docs/TAX-FILING.md "Voluntary disclosures"): the box figures, reason and FTA reference are
-- sealed with the company key; the dates stay in plaintext for the deadline reminders.
CREATE TABLE disclosures (
    id           UUID PRIMARY KEY,
    company_id   UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    kind         TEXT NOT NULL CHECK (kind IN ('vat', 'excise', 'ct')),
    period_start DATE NOT NULL,
    status       TEXT NOT NULL CHECK (status IN ('draft', 'approved', 'submitted')),
    aware_on     DATE NOT NULL,
    submitted_on DATE,
    data         BYTEA NOT NULL,
    created_by   UUID REFERENCES users(id) ON DELETE SET NULL,
    created_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at   TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX disclosures_period_idx ON disclosures (company_id, kind, period_start);

CREATE TABLE tax_account_entries (
    id            UUID PRIMARY KEY,
    company_id    UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    kind          TEXT NOT NULL CHECK (kind IN ('vat', 'excise', 'ct')),
    -- The return (its first day) the entry belongs to; none for a credit from before the app or an FTA offset outside it.
    period_start  DATE,
    disclosure_id UUID REFERENCES disclosures(id) ON DELETE CASCADE,
    entry         TEXT NOT NULL CHECK (entry IN ('assessed', 'payment', 'penalty', 'opening', 'offset', 'refund_requested',
                                                 'refund_decided', 'refund_paid')),
    amount        NUMERIC(18, 2) NOT NULL,
    on_date       DATE NOT NULL,
    -- `assessed`: when the tax is due; `assessed` and `opening`: the last day of the period the credit arose in.
    due_on        DATE,
    origin_end    DATE,
    -- `refund_decided` and `refund_paid`: the `refund_requested` entry they answer.
    refund_id     UUID,
    reference     TEXT,
    bank_tx_id    UUID UNIQUE REFERENCES bank_transactions(id) ON DELETE SET NULL,
    created_by    UUID REFERENCES users(id) ON DELETE SET NULL,
    created_at    TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX tax_account_entries_company_idx ON tax_account_entries (company_id, kind, period_start);
-- One assessment per filed return: filing writes it once.
CREATE UNIQUE INDEX tax_account_assessed_once ON tax_account_entries (company_id, kind, period_start)
    WHERE entry = 'assessed' AND disclosure_id IS NULL;

-- FTA Decision 13/2026, Decree-Law Art. 54 (bis): keep input VAT of purchases whose supplier and supply checks are not
-- complete out of box 9 until they are (docs/TAX-FILING.md "Deferring unverified input VAT"). Off for every company;
-- `defer_unverified_vat_since` is the first day it was ever on and stays, so what it deferred is released when it is off.
ALTER TABLE companies ADD COLUMN defer_unverified_vat BOOLEAN NOT NULL DEFAULT false;
ALTER TABLE companies ADD COLUMN defer_unverified_vat_since DATE;
