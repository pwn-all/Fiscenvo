-- Sales orders and delivery notes (docs/SALES-ORDERS.md). Lines, customers, dates and proofs of delivery are
-- encrypted with the company key; plaintext columns hold only what queries need (ids, numbers, statuses,
-- links). Nothing existing changes: invoices, quotes and stock recorded before this migration keep their meaning.

ALTER TABLE companies
    ADD COLUMN sales_order_seq BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN delivery_note_seq BIGINT NOT NULL DEFAULT 0;

-- A confirmed customer order between the quote and the invoices: draft → confirmed → closed, or cancelled.
-- `quote_id` links the quote it was made from (at most one order per quote).
CREATE TABLE sales_orders (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    number TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'draft' CHECK (status IN ('draft', 'confirmed', 'closed', 'cancelled')),
    quote_id UUID,
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (company_id, number)
);
CREATE INDEX sales_orders_company_idx ON sales_orders(company_id, created_at DESC);
CREATE UNIQUE INDEX sales_orders_quote_idx ON sales_orders(quote_id) WHERE quote_id IS NOT NULL;

-- Goods handed over to a customer, from an order or on their own: draft → delivered (stock leaves on the
-- delivery date) or cancelled. `pod_file_enc` is the photo or signature of the proof of delivery.
CREATE TABLE delivery_notes (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    number TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'draft' CHECK (status IN ('draft', 'delivered', 'cancelled')),
    sales_order_id UUID REFERENCES sales_orders(id) ON DELETE CASCADE,
    data BYTEA NOT NULL,
    pod_file_enc BYTEA,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (company_id, number)
);
CREATE INDEX delivery_notes_company_idx ON delivery_notes(company_id, created_at DESC);
CREATE INDEX delivery_notes_order_idx ON delivery_notes(sales_order_id) WHERE sales_order_id IS NOT NULL;
