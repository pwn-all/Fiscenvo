-- Historic sealed receipts are replayed from inception with the company key. Keep locked deductions on the old basis.
ALTER TABLE companies ADD COLUMN excise_paid_from date;
UPDATE companies c SET excise_paid_from = greatest(c.books_closed_until, (
    SELECT max(period_end) FROM filings WHERE company_id=c.id AND status IN ('approved','submitted','filed')
)) + 1;

CREATE TABLE asset_classes (
    id uuid PRIMARY KEY,
    company_id uuid NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    data bytea NOT NULL
);
CREATE INDEX asset_classes_company ON asset_classes(company_id);
CREATE TABLE leases (
    id uuid PRIMARY KEY,
    company_id uuid NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    data bytea NOT NULL
);
CREATE INDEX leases_company ON leases(company_id);
