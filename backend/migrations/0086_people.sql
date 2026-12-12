-- People (HR) and recruitment (docs/PEOPLE.md). Personal data is sealed with the company key. Plaintext columns
-- are identifiers and only what the key-less expiry reminders and the applicant retention purge need (a
-- document's kind, status and expiry date; an applicant's status, stage and decision time), like contracts.

-- The HR profile of a payroll employee (department, manager, contract, contacts, checklists, assets); the
-- pay stays in `data`. `user_id`: the employee's own login, for self-service.
ALTER TABLE employees ADD COLUMN hr_enc BYTEA;
ALTER TABLE employees ADD COLUMN user_id UUID REFERENCES users(id) ON DELETE SET NULL;
CREATE UNIQUE INDEX employees_user_idx ON employees (company_id, user_id);

-- Passport, residence visa, Emirates ID, work permit, health insurance, driving licence and others.
-- `pending`: uploaded by the employee, waiting for HR; `replaced`: a newer one of the same kind was accepted.
CREATE TABLE employee_documents (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    employee_id UUID NOT NULL REFERENCES employees(id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('current', 'pending', 'rejected', 'replaced')),
    expires_on DATE,
    -- The smallest reminder stage (days before expiry) already emailed.
    reminded INT,
    data BYTEA NOT NULL,
    file_enc BYTEA,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX employee_documents_employee_idx ON employee_documents (company_id, employee_id);
CREATE INDEX employee_documents_expiry_idx ON employee_documents (expires_on) WHERE status = 'current';

-- Reminder stages and applicant retention are plaintext for the key-less housekeeping; the pipeline is sealed.
CREATE TABLE people_settings (
    company_id UUID PRIMARY KEY REFERENCES companies(id) ON DELETE CASCADE,
    reminder_days INT[] NOT NULL DEFAULT '{60,30,7}',
    retention_days INT NOT NULL DEFAULT 180,
    data BYTEA
);

CREATE TABLE job_positions (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    status TEXT NOT NULL CHECK (status IN ('draft', 'open', 'closed')),
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX job_positions_company_idx ON job_positions (company_id);

-- An application from the careers page arrives `sealed` to the careers key (no member is there to hold the
-- company key) and is opened into `data` and `cv_file_enc` by the next member who lists applicants.
CREATE TABLE applicants (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    job_id UUID REFERENCES job_positions(id) ON DELETE SET NULL,
    status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'hired', 'rejected')),
    stage TEXT NOT NULL DEFAULT '',
    sealed BYTEA,
    data BYTEA,
    cv_file_enc BYTEA,
    decided_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CHECK ((sealed IS NULL) <> (data IS NULL))
);
CREATE INDEX applicants_company_idx ON applicants (company_id);
CREATE INDEX applicants_rejected_idx ON applicants (decided_at) WHERE status = 'rejected';

-- The public careers page: the published snapshot (what the company chose to publish: its name and open
-- positions) and the key pair applications are sealed to; the secret key is sealed with the company key.
CREATE TABLE careers (
    company_id UUID PRIMARY KEY REFERENCES companies(id) ON DELETE CASCADE,
    id UUID NOT NULL UNIQUE,
    active BOOLEAN NOT NULL DEFAULT true,
    page JSONB NOT NULL DEFAULT '{}',
    open_jobs UUID[] NOT NULL DEFAULT '{}',
    public_key BYTEA NOT NULL,
    secret_enc BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    refreshed_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
