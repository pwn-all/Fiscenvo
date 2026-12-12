-- Inventory depth: assembly orders (kits and bills of materials live in the item's encrypted data) and
-- landed costs. Batches, serials and bins need no table of their own: stock movements, invoice lines and
-- transfers name them inside their encrypted documents, and stock is read from those (`lots.rs`).
-- Both tables hold one encrypted document per row (company key, AAD `table:id`); plaintext columns hold only
-- what queries need. Nothing existing changes.

ALTER TABLE companies
    ADD COLUMN stock_assembly_seq BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN stock_landed_seq BIGINT NOT NULL DEFAULT 0;

-- Assembly and disassembly orders: done (components consumed, finished units produced) or cancelled.
CREATE TABLE stock_assemblies (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    number TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'done' CHECK (status IN ('done', 'cancelled')),
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (company_id, number)
);
CREATE INDEX stock_assemblies_company_idx ON stock_assemblies(company_id, created_at DESC);

-- Landed costs: a purchase's freight, duty, insurance or clearing added to received goods; posted or cancelled.
CREATE TABLE stock_landed_costs (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    number TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'posted' CHECK (status IN ('posted', 'cancelled')),
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (company_id, number)
);
CREATE INDEX stock_landed_costs_company_idx ON stock_landed_costs(company_id, created_at DESC);
