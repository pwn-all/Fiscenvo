-- IBANs checked with the company's bank through the bank bridge (`verify_iban`, docs/BANK-CONNECTORS.md): a
-- supplier's account (FTA Decision 13/2026 Art. 3(4)(a), docs/SUPPLIERS.md) or an employee's salary account before a
-- WPS file (docs/PAYROLL.md). The bank's answer is sealed with the company key and kept as evidence; the supplier or
-- employee is not a foreign key, so the record outlives them.
CREATE TABLE iban_checks (
    id          UUID PRIMARY KEY,
    company_id  UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    subject     TEXT NOT NULL CHECK (subject IN ('supplier', 'employee')),
    subject_id  UUID NOT NULL,
    created_by  UUID REFERENCES users(id) ON DELETE SET NULL,
    data        BYTEA NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX iban_checks_subject_idx ON iban_checks (company_id, subject, subject_id, created_at DESC);
