-- WPS salary files sent to the bank through the bank bridge (docs/PAYROLL.md "Through the bank"). The id is the
-- idempotency key the bridge derives the bank's reference from: a file sent again is the same instruction.
-- `data` is sealed with the company key (the file as sent, the bank's reference and its word per record).
-- unknown (sent, no answer yet), processing, completed, partial (some records not paid) or rejected (nothing paid).
CREATE TABLE payroll_bank_files (
    id         uuid PRIMARY KEY,
    company_id uuid NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    run_id     uuid NOT NULL REFERENCES payroll_runs(id) ON DELETE CASCADE,
    status     text NOT NULL CHECK (status IN ('unknown', 'processing', 'completed', 'partial', 'rejected')),
    -- Kept when the member leaves: an instruction to a bank is never forgotten.
    created_by uuid REFERENCES users(id) ON DELETE SET NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    -- When it last left for the bank: a file the bank does not list goes again only a while after.
    sent_at    timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    data       bytea NOT NULL
);
-- One instruction per run with the bank at a time: another only after the bank rejected it.
CREATE UNIQUE INDEX payroll_bank_files_live ON payroll_bank_files (run_id) WHERE status <> 'rejected';
CREATE INDEX payroll_bank_files_company ON payroll_bank_files (company_id, status);
