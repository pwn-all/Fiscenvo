-- UAE PASS credentials are a secret (write-only, left out of backups). Existing signature links stay
-- simple: the column defaults, and the inserts that do not name it keep working.
CREATE TABLE uaepass_settings (
    company_id UUID PRIMARY KEY REFERENCES companies (id) ON DELETE CASCADE,
    data BYTEA NOT NULL
);

ALTER TABLE file_links ADD COLUMN sign_method TEXT NOT NULL DEFAULT 'simple';
