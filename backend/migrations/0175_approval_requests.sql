-- Approvals of sales invoices, credit notes, purchase orders and manual journals, and of bills that their purchase
-- order's matching held from payment (docs/PURCHASING.md "Approvals"; B089, B092). One row per submission, `pending`
-- until an admin or the owner other than the maker decides. What was submitted (label, amount, the record's version)
-- and the decision (who, when, why) are sealed with the company key in `data`; the kind, the record, the state and
-- the submitter are plaintext so the queue, the books (a journal not approved does not post) and payment batches (a
-- held bill is not paid) read them without the key. Nothing to backfill: without a request every record is as before.
CREATE TABLE approval_requests (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('invoice', 'credit_note', 'purchase_order', 'journal', 'bill')),
    record_id UUID NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'approved', 'rejected')),
    submitted_by UUID REFERENCES users(id) ON DELETE SET NULL,
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
-- At most one open request per record.
CREATE UNIQUE INDEX approval_requests_open ON approval_requests (company_id, kind, record_id) WHERE status = 'pending';
CREATE INDEX approval_requests_record ON approval_requests (company_id, record_id);
