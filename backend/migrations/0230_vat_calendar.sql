-- B169, B173, B175: assigned first and final VAT periods (and annual ones), the VAT group registration, and the day
-- sugar values need an accepted laboratory report.
ALTER TABLE companies
    DROP CONSTRAINT companies_vat_period_months_check,
    ADD CHECK (vat_period_months IN (1, 3, 12)),
    ADD COLUMN vat_first_period_end date,
    ADD COLUMN vat_final_period_end date,
    ADD COLUMN vat_group_enc bytea,
    -- Plaintext like the VAT calendar, for reminders: the periods a VAT group's representative files for this member.
    ADD COLUMN vat_group_from date,
    ADD COLUMN vat_group_until date,
    ADD COLUMN excise_evidence_from date;

-- Keep pre-upgrade valuations through the last protected day.
UPDATE companies c SET excise_evidence_from = greatest(c.books_closed_until,
    (SELECT max(period_end) FROM filings WHERE company_id=c.id AND kind='excise'
        AND status IN ('approved','submitted','filed'))) + 1;

-- Periods of a VAT group member closed by its representative's filed return.
CREATE TABLE vat_group_periods (
    company_id uuid NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    period_start date NOT NULL,
    period_end date NOT NULL,
    PRIMARY KEY (company_id, period_start)
);
