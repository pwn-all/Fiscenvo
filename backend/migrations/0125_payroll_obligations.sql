-- Payroll obligations (docs/PAYROLL.md): final settlements as off-cycle runs, employee loans and advances, payroll
-- due reminders, experience certificates. Existing runs become regular runs and keep their meaning.

-- A run is a month's regular payroll or one leaver's final settlement; only regular runs are one a month.
ALTER TABLE payroll_runs ADD COLUMN kind TEXT NOT NULL DEFAULT 'regular' CHECK (kind IN ('regular', 'settlement'));
-- A settlement's due date (contract end + 14 days, Decree-Law 33/2021 Art. 53), in plaintext: the hourly reminders
-- hold no company key.
ALTER TABLE payroll_runs ADD COLUMN due_on DATE;
ALTER TABLE payroll_runs DROP CONSTRAINT payroll_runs_company_id_month_key;
CREATE UNIQUE INDEX payroll_runs_regular_month ON payroll_runs (company_id, month) WHERE kind = 'regular';

-- Loans and salary advances to employees, recovered through payroll; the terms are sealed with the company key.
CREATE TABLE employee_loans (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    employee_id UUID NOT NULL REFERENCES employees(id) ON DELETE CASCADE,
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX employee_loans_company_idx ON employee_loans (company_id, employee_id);

-- Payroll reminders already emailed, one row per stage ('payday:2026-11:3', 'settlement:<run id>').
CREATE TABLE payroll_reminders (
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    stage TEXT NOT NULL,
    sent_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (company_id, stage)
);

-- Certificates issued to employees (Decree-Law 33/2021 Art. 13(11)), numbered per company and kind; what was printed
-- is sealed.
CREATE TABLE employee_certificates (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    employee_id UUID NOT NULL REFERENCES employees(id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    number INT NOT NULL,
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (company_id, kind, number)
);
