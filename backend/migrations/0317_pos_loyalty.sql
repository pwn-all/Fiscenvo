-- Loyalty points (docs/POS.md "Loyalty"): what the issued POS documents counted so far hold, sealed with the company
-- key, so a balance decrypts only the documents written since (`pos::points_events`) and nothing decrypted is kept in
-- server memory between requests. Derived from the documents: counted again when missing or out of step, left out of
-- backups.
CREATE TABLE pos_loyalty (
    company_id UUID PRIMARY KEY REFERENCES companies(id) ON DELETE CASCADE,
    data       BYTEA NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
-- The documents after the checkpoint, in the till's order.
CREATE INDEX pos_sales_company_order ON pos_sales (company_id, created_at, invoice_id);
