-- Price lists (B153, docs/ITEMS.md "Price lists"): a percent markup or markdown of the catalogue price and per-item
-- prices with quantity breaks, valid between dates, assigned to customers and POS registers. Everything but the ids
-- and timestamps is sealed with the company key.

CREATE TABLE price_lists (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies (id) ON DELETE CASCADE,
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX price_lists_company ON price_lists (company_id);
