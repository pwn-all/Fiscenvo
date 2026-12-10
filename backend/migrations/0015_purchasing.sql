-- Purchase orders and expense approvals. Business data is encrypted with the company key; plaintext
-- columns hold only what queries need (number, status, links, approval state).

ALTER TABLE companies ADD COLUMN po_seq BIGINT NOT NULL DEFAULT 0;

-- A purchase order is a commitment, not a booking: nothing reaches the ledger until goods are
-- received (stock) or the order is billed (`expense_id`, the purchase it became).
CREATE TABLE purchase_orders (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    number TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'draft',
    expense_id UUID REFERENCES expenses(id) ON DELETE SET NULL,
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (company_id, number)
);
CREATE INDEX purchase_orders_company_idx ON purchase_orders(company_id, created_at DESC);

-- Expense approvals. `approval` NULL means approved (or approvals were off): only those expenses
-- reach the VAT return, the ledger and Corporate Tax. `approval_enc` keeps the decision (who, when,
-- comment), encrypted.
ALTER TABLE expenses
    ADD COLUMN approval TEXT CHECK (approval IN ('pending', 'rejected')),
    ADD COLUMN submitted_by UUID REFERENCES users(id) ON DELETE SET NULL,
    ADD COLUMN approval_enc BYTEA;
CREATE INDEX expenses_pending_idx ON expenses(company_id) WHERE approval IS NOT NULL;

-- Per-company purchasing settings (approval rules), encrypted.
CREATE TABLE purchasing_settings (
    company_id UUID PRIMARY KEY REFERENCES companies(id) ON DELETE CASCADE,
    data BYTEA NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
