-- CRM (docs/CRM.md): a configurable sales pipeline with deals, notes and activities on customers,
-- tasks, and contracts with their files. Everything a person typed is sealed with the company key.
-- Plaintext columns are only what background reminders need without a key: the assignee, due and
-- end dates, done flags and when a reminder was last sent.

CREATE TABLE crm_settings (
    company_id uuid PRIMARY KEY REFERENCES companies(id) ON DELETE CASCADE,
    data bytea NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE crm_deals (
    id uuid PRIMARY KEY,
    company_id uuid NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    data bytea NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    deleted_at timestamptz,
    deleted_by uuid REFERENCES users(id) ON DELETE SET NULL
);
CREATE INDEX crm_deals_company_idx ON crm_deals (company_id) WHERE deleted_at IS NULL;

CREATE TABLE crm_notes (
    id uuid PRIMARY KEY,
    company_id uuid NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    data bytea NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    deleted_at timestamptz,
    deleted_by uuid REFERENCES users(id) ON DELETE SET NULL
);
CREATE INDEX crm_notes_company_idx ON crm_notes (company_id) WHERE deleted_at IS NULL;

CREATE TABLE crm_tasks (
    id uuid PRIMARY KEY,
    company_id uuid NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    assignee_id uuid REFERENCES users(id) ON DELETE SET NULL,
    due_date date,
    done boolean NOT NULL DEFAULT false,
    reminded_on date,
    data bytea NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    deleted_at timestamptz,
    deleted_by uuid REFERENCES users(id) ON DELETE SET NULL
);
CREATE INDEX crm_tasks_company_idx ON crm_tasks (company_id) WHERE deleted_at IS NULL;
CREATE INDEX crm_tasks_due_idx ON crm_tasks (due_date) WHERE NOT done AND deleted_at IS NULL;

CREATE TABLE contracts (
    id uuid PRIMARY KEY,
    company_id uuid NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    mime text NOT NULL,
    size integer NOT NULL,
    file_enc bytea NOT NULL,
    data bytea NOT NULL,
    end_date date,
    notice_date date,
    reminded_on date,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    deleted_at timestamptz,
    deleted_by uuid REFERENCES users(id) ON DELETE SET NULL
);
CREATE INDEX contracts_company_idx ON contracts (company_id) WHERE deleted_at IS NULL;
