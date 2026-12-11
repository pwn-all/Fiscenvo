-- Inventory beyond one stock count: locations, transfers between them, stock counts and the default
-- location per company and member. Names, addresses, lines and quantities are encrypted with the
-- company key; plaintext columns hold only what queries need (ids, numbers, statuses, the main flag).
-- Nothing existing changes: stock movements and invoices recorded before this migration carry no
-- location and belong to the company's main location, created on first use (`inventory.rs`).

CREATE TABLE stock_locations (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    -- The location of everything recorded without one. Exactly one per company; never archived.
    main BOOLEAN NOT NULL DEFAULT false,
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX stock_locations_company_idx ON stock_locations(company_id);
CREATE UNIQUE INDEX stock_locations_main_idx ON stock_locations(company_id) WHERE main;

ALTER TABLE companies
    ADD COLUMN stock_transfer_seq BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN stock_count_seq BIGINT NOT NULL DEFAULT 0;

-- Transfers: draft → sent (units leave the source, in transit) → received (units arrive), or cancelled.
CREATE TABLE stock_transfers (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    number TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'draft' CHECK (status IN ('draft', 'sent', 'received', 'cancelled')),
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (company_id, number)
);
CREATE INDEX stock_transfers_company_idx ON stock_transfers(company_id, created_at DESC);

-- Stock counts: draft (counting) → submitted → approved (adjustments recorded), or cancelled.
CREATE TABLE stock_counts (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    number TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'draft' CHECK (status IN ('draft', 'submitted', 'approved', 'cancelled')),
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (company_id, number)
);
CREATE INDEX stock_counts_company_idx ON stock_counts(company_id, created_at DESC);

-- Default location for the company and per member (encrypted).
CREATE TABLE inventory_settings (
    company_id UUID PRIMARY KEY REFERENCES companies(id) ON DELETE CASCADE,
    data BYTEA NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
