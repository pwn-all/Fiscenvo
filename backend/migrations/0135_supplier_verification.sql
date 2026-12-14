-- Supplier checks before input tax is deducted (FTA Decision 13/2026 Arts. 3 and 5; docs/SUPPLIERS.md
-- "Verification"). Sealed with the company key; the supplier profile is not a foreign key, so the record of a check
-- outlives a deleted profile (it keeps the supplier's name and TRN as checked).
CREATE TABLE supplier_checks (
    id          UUID PRIMARY KEY,
    company_id  UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    supplier_id UUID NOT NULL,
    created_by  UUID REFERENCES users(id) ON DELETE SET NULL,
    data        BYTEA NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX supplier_checks_supplier_idx ON supplier_checks (company_id, supplier_id);

-- The company's documented verification policy: who implements, reviews and supervises the checks (Art. 5(4)).
CREATE TABLE supplier_check_settings (
    company_id UUID PRIMARY KEY REFERENCES companies(id) ON DELETE CASCADE,
    data       BYTEA NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
