-- Suppliers (docs/SUPPLIERS.md): a supplier's payee details, a private portal link per supplier, and supplier
-- payment batches (ISO 20022 pain.001 or CSV files for the bank). New tables and one counter column with a
-- constant default: safe on databases with existing data.

-- A supplier's profile: name, TRN, email and bank details (IBAN, BIC), sealed with the company key. Orders
-- and purchases find their supplier by TRN, else by name, as before (`purchasing::Supplier::key`).
CREATE TABLE suppliers (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX suppliers_company_idx ON suppliers(company_id);

-- Supplier portal: the customer portal's design (0054_portal.sql). `blob` is encrypted with the link key that
-- travels only in the URL fragment; `key_enc` keeps it sealed with the company key. What the supplier sends
-- (invoice files, a note with an answer) is sealed to `upload_public` (X25519) at once, so the server cannot
-- read it on its own; `upload_secret_enc` (sealed with the company key) opens it in a member's request.
CREATE TABLE supplier_portals (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    supplier_id UUID NOT NULL REFERENCES suppliers(id) ON DELETE CASCADE,
    nonce BYTEA NOT NULL,
    blob BYTEA NOT NULL,
    key_enc BYTEA NOT NULL,
    proof_hash BYTEA NOT NULL,
    upload_public BYTEA NOT NULL,
    upload_secret_enc BYTEA NOT NULL,
    -- Orders the supplier may still acknowledge or reject, and those it may send an invoice for: [{ id }].
    open_orders JSONB NOT NULL DEFAULT '[]'::jsonb,
    bill_orders JSONB NOT NULL DEFAULT '[]'::jsonb,
    expires_at TIMESTAMPTZ,
    revoked_at TIMESTAMPTZ,
    views INTEGER NOT NULL DEFAULT 0,
    last_viewed_at TIMESTAMPTZ,
    refreshed_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX supplier_portals_supplier_idx ON supplier_portals(company_id, supplier_id) WHERE revoked_at IS NULL;

-- A supplier's answer to a purchase order, once per order. Written into the encrypted order (with the note)
-- by the next member request (`applied_at`).
CREATE TABLE supplier_portal_answers (
    id UUID PRIMARY KEY,
    portal_id UUID NOT NULL REFERENCES supplier_portals(id) ON DELETE CASCADE,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    po_id UUID NOT NULL UNIQUE REFERENCES purchase_orders(id) ON DELETE CASCADE,
    decision TEXT NOT NULL CHECK (decision IN ('accepted', 'rejected')),
    note_sealed BYTEA,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    applied_at TIMESTAMPTZ
);
CREATE INDEX supplier_portal_answers_pending_idx ON supplier_portal_answers(company_id) WHERE applied_at IS NULL;

-- An invoice (PDF or PINT AE XML) a supplier sent against an order, sealed until a member's request moves it
-- into the purchases inbox (incoming e-invoices or the document inbox) and drops the sealed copy.
CREATE TABLE supplier_uploads (
    id UUID PRIMARY KEY,
    portal_id UUID NOT NULL REFERENCES supplier_portals(id) ON DELETE CASCADE,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    po_id UUID REFERENCES purchase_orders(id) ON DELETE SET NULL,
    kind TEXT NOT NULL CHECK (kind IN ('pdf', 'xml')),
    sealed BYTEA,
    landed_id UUID,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    opened_at TIMESTAMPTZ
);
CREATE INDEX supplier_uploads_pending_idx ON supplier_uploads(company_id) WHERE sealed IS NOT NULL;
CREATE INDEX supplier_uploads_portal_idx ON supplier_uploads(portal_id);

-- Supplier payment batches: bills paid together from one bank account. Amounts, payees and IBANs are sealed
-- (`data`); status, the bank account and the members who made and approved it are
-- plaintext ids and states.
ALTER TABLE companies ADD COLUMN payment_batch_seq BIGINT NOT NULL DEFAULT 0;
CREATE TABLE payment_batches (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    number TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('pending', 'approved', 'sent', 'paid', 'cancelled')),
    account_id UUID NOT NULL REFERENCES bank_accounts(id) ON DELETE CASCADE,
    created_by UUID REFERENCES users(id) ON DELETE SET NULL,
    approved_by UUID REFERENCES users(id) ON DELETE SET NULL,
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (company_id, number)
);
CREATE INDEX payment_batches_company_idx ON payment_batches(company_id, created_at DESC);

-- The bills of a batch. A bill is in at most one live batch (not cancelled) at a time.
CREATE TABLE payment_batch_items (
    batch_id UUID NOT NULL REFERENCES payment_batches(id) ON DELETE CASCADE,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    expense_id UUID NOT NULL,
    live BOOLEAN NOT NULL DEFAULT true,
    PRIMARY KEY (batch_id, expense_id)
);
CREATE UNIQUE INDEX payment_batch_items_live_idx ON payment_batch_items(company_id, expense_id) WHERE live;

-- Owner's rules for supplier payments: the amount above which a second member approves a batch, and the
-- column layout of the generic CSV file. Sealed.
CREATE TABLE payment_batch_settings (
    company_id UUID PRIMARY KEY REFERENCES companies(id) ON DELETE CASCADE,
    data BYTEA NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Invoices suppliers send in their portal land among the incoming e-invoices as `source = 'supplier'`. Every
-- existing row passes the wider check.
ALTER TABLE inbound_invoices DROP CONSTRAINT inbound_invoices_source_check;
ALTER TABLE inbound_invoices ADD CONSTRAINT inbound_invoices_source_check CHECK (source IN ('upload', 'inbox', 'supplier'));
