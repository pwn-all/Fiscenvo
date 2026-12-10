-- Catalogue and inventory. Item details and stock movements are encrypted with the company key;
-- only ids, the item a movement belongs to and timestamps are plaintext. Items are archived, never deleted.
CREATE TABLE items (
    id          UUID PRIMARY KEY,
    company_id  UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    data        BYTEA NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX items_company_idx ON items(company_id);

-- Opening stock, receipts and adjustments. Sales are derived from issued invoices, not stored here.
CREATE TABLE stock_movements (
    id          UUID PRIMARY KEY,
    company_id  UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    item_id     UUID NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    data        BYTEA NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX stock_movements_company_idx ON stock_movements(company_id, item_id);
