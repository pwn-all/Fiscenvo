-- The current link on time_entries can change while a draft is in the trash.
-- Preserve the identity and version reserved by each draft until the invoice is purged.
-- No entry FK: deleting released time must not erase the old draft's evidence.
CREATE TABLE project_time_billings (
    invoice_id UUID NOT NULL REFERENCES invoices(id) ON DELETE CASCADE,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    entry_id UUID NOT NULL,
    entry_version TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (invoice_id, entry_id)
);
CREATE INDEX project_time_billings_company_idx ON project_time_billings(company_id);
INSERT INTO project_time_billings (invoice_id, company_id, entry_id, entry_version)
SELECT t.invoice_id, t.company_id, t.id, t.updated_at
FROM time_entries t JOIN invoices i ON i.id = t.invoice_id AND i.company_id = t.company_id
WHERE i.status = 'draft';
