-- Full backups (docs/BACKUP.md): export and restore jobs and the zip parts they produce or receive.
-- The parts are already AES-encrypted with the user's backup password; `info` holds counts, part sizes
-- and error codes only, never business data. Rows expire within hours (hourly housekeeping).
CREATE TABLE backup_jobs (
    id uuid PRIMARY KEY,
    company_id uuid NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    user_id uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    kind text NOT NULL CHECK (kind IN ('export', 'restore')),
    status text NOT NULL,
    info jsonb NOT NULL DEFAULT '{}',
    expires_at timestamptz NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX backup_jobs_company_idx ON backup_jobs (company_id, user_id);
CREATE INDEX backup_jobs_expiry_idx ON backup_jobs (expires_at);

-- A part (export) or an uploaded file (restore) in chunks of up to 4 MiB, read back in order.
CREATE TABLE backup_chunks (
    job_id uuid NOT NULL REFERENCES backup_jobs(id) ON DELETE CASCADE,
    part integer NOT NULL,
    seq integer NOT NULL,
    bytes bytea NOT NULL, -- not `data`: that name marks company-key ciphertext for the rotation guard test
    PRIMARY KEY (job_id, part, seq)
);
