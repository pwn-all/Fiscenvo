-- Payroll: employees and monthly runs, encrypted with the company key like every business record.
-- Employer WPS settings (establishment ID, routing code) live in companies.payroll_enc.
ALTER TABLE companies ADD COLUMN payroll_enc BYTEA;

CREATE TABLE employees (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX employees_company_idx ON employees(company_id);

CREATE TABLE payroll_runs (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    month DATE NOT NULL, -- first day of the salary month
    status TEXT NOT NULL DEFAULT 'draft' CHECK (status IN ('draft', 'approved', 'paid')),
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (company_id, month)
);
