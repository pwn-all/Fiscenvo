-- Optional expiry on any file (plaintext, like employee_documents): housekeeping has no company key.
-- reminded NULL: not yet emailed. 0: stop (archived; a file in the trash is left out by deleted_at). A stage number:
-- that stage was sent.
ALTER TABLE files ADD COLUMN expires_on DATE;
ALTER TABLE files ADD COLUMN reminded INT;
CREATE INDEX files_expiring ON files (company_id, expires_on) WHERE expires_on IS NOT NULL AND deleted_at IS NULL;

-- Opt-in AML profile. none until an owner turns it on; enabled_on is the first day events count,
-- so payments already on file do not become cases. The MLRO's name is sealed.
CREATE TABLE aml_settings (
    company_id UUID PRIMARY KEY REFERENCES companies (id) ON DELETE CASCADE,
    profile TEXT NOT NULL DEFAULT 'none' CHECK (profile IN ('none', 'dpms', 'broker')),
    window_days INT NOT NULL DEFAULT 30,
    enabled_on DATE,
    data BYTEA NOT NULL
);

-- One row per source document. The amount is sealed; the method, the day and the contact are plaintext
-- so a linked window can be summed only after unsealing, and a replay of the same source is ignored.
CREATE TABLE aml_events (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies (id) ON DELETE CASCADE,
    contact_id UUID,
    occurred_on DATE NOT NULL,
    method TEXT NOT NULL,
    source_kind TEXT NOT NULL,
    source_id UUID NOT NULL,
    case_id UUID,
    data BYTEA NOT NULL,
    UNIQUE (company_id, source_kind, source_id)
);
CREATE INDEX aml_events_contact ON aml_events (company_id, contact_id, occurred_on);

-- Cases are kept at least five years and are not part of the 30-day trash. Status and the due date are
-- plaintext so a reminder can be a count. The report body is sealed.
CREATE TABLE aml_cases (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies (id) ON DELETE CASCADE,
    contact_id UUID,
    report_kind TEXT NOT NULL CHECK (report_kind IN ('dpmsr', 'rear')),
    status TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'filed', 'cannot_complete')),
    due_on DATE NOT NULL,
    goaml_ref TEXT,
    reminded INT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    data BYTEA NOT NULL
);
CREATE INDEX aml_cases_open ON aml_cases (company_id, due_on) WHERE status = 'open';
