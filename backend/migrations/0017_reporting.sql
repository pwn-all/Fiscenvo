-- Budgets (per company, encrypted with the company key) and consolidation groups (per user,
-- encrypted with a key derived from the user's own secret). docs/BUDGETS.md, docs/CONSOLIDATION.md.

CREATE TABLE budgets (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    -- First day of the financial year the budget covers (not secret: the year end is a plain column too).
    start_date DATE NOT NULL,
    is_default BOOLEAN NOT NULL DEFAULT false,
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX budgets_company_idx ON budgets(company_id, start_date);
CREATE UNIQUE INDEX budgets_one_default ON budgets(company_id, start_date) WHERE is_default;

CREATE TABLE consolidation_groups (
    id UUID PRIMARY KEY,
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    -- Name, year end and member companies, sealed with the user's key (not a company key, so key
    -- rotation does not touch it).
    sealed BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX consolidation_groups_user_idx ON consolidation_groups(user_id);
