-- Direct debits (docs/DIRECT-DEBITS.md): customers' mandates registered with their banks through the company's bank
-- connection, and collections of issued invoices under them, in one payment or in instalments. What they hold (the
-- payer's details, amounts, the bank's references, each instruction's idempotency key) is sealed with the company key
-- in `data`; ids and states are plaintext so automation finds the open ones. Nothing to backfill: new records only.
CREATE TABLE dd_settings (
    company_id UUID PRIMARY KEY REFERENCES companies(id) ON DELETE CASCADE,
    data BYTEA NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE dd_mandates (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    customer_id UUID NOT NULL REFERENCES customers(id) ON DELETE CASCADE,
    -- `unknown`: sent, the bank's answer was lost (sent again with the same key).
    status TEXT NOT NULL CHECK (status IN ('unknown', 'pending', 'active', 'rejected', 'cancelled', 'expired')),
    -- Kept when the member leaves: an instruction to a bank is never forgotten.
    created_by UUID REFERENCES users(id) ON DELETE SET NULL,
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX dd_mandates_customer_idx ON dd_mandates (company_id, customer_id);

CREATE TABLE dd_collections (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    invoice_id UUID NOT NULL REFERENCES invoices(id) ON DELETE CASCADE,
    mandate_id UUID NOT NULL REFERENCES dd_mandates(id) ON DELETE CASCADE,
    status TEXT NOT NULL CHECK (status IN ('pending_approval', 'approved', 'rejected', 'cancelled', 'done')),
    created_by UUID REFERENCES users(id) ON DELETE SET NULL,
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX dd_collections_invoice_idx ON dd_collections (company_id, invoice_id);
-- One collection of an invoice at a time: another once it is done, cancelled or rejected.
CREATE UNIQUE INDEX dd_collections_live ON dd_collections (invoice_id) WHERE status IN ('pending_approval', 'approved');

-- A collection waits for the company's approval rule like the other documents (approvals.rs).
ALTER TABLE approval_requests DROP CONSTRAINT approval_requests_kind_check;
ALTER TABLE approval_requests ADD CONSTRAINT approval_requests_kind_check
    CHECK (kind IN ('invoice', 'credit_note', 'purchase_order', 'journal', 'bill', 'dd_collection'));
