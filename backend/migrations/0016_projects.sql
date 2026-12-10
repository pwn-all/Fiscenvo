-- Projects and time tracking. Project details and time entries are encrypted with the company key;
-- plaintext: ids, the project and member a time entry belongs to, the invoice that billed it and when
-- a running timer started. Projects are archived, never deleted.
CREATE TABLE projects (
    id          UUID PRIMARY KEY,
    company_id  UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    data        BYTEA NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX projects_company_idx ON projects(company_id);

CREATE TABLE time_entries (
    id             UUID PRIMARY KEY,
    company_id     UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    project_id     UUID NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    user_id        UUID REFERENCES users(id) ON DELETE SET NULL,
    -- The invoice (draft or issued) that billed the entry; trashing that invoice releases it again.
    invoice_id     UUID REFERENCES invoices(id) ON DELETE SET NULL,
    -- Set while the member's timer runs; the duration is written when it stops.
    running_since  TIMESTAMPTZ,
    data           BYTEA NOT NULL,
    created_at     TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at     TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX time_entries_company_idx ON time_entries(company_id, project_id);
CREATE UNIQUE INDEX time_entries_one_timer ON time_entries(company_id, user_id) WHERE running_since IS NOT NULL;

-- Project expenses re-billed to the customer, with the invoice that did it.
CREATE TABLE project_expense_billings (
    expense_id  UUID PRIMARY KEY REFERENCES expenses(id) ON DELETE CASCADE,
    company_id  UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    invoice_id  UUID NOT NULL REFERENCES invoices(id) ON DELETE CASCADE
);
CREATE INDEX project_expense_billings_company_idx ON project_expense_billings(company_id);
