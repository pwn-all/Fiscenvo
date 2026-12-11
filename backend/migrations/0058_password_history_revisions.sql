-- FTA Tax Accounting Software checklist (docs/COMPLIANCE.md): password history and amendment history.

-- Verifiers of a user's previous passwords, so a change, reset or recovery cannot reuse one of the last five
-- (the current one in users plus these four). The same values users holds: salt, Argon2id parameters and the
-- SHA-256 of the HKDF auth key. Never a password or a KEK; the old encrypted private key is not kept either.
CREATE TABLE password_history (
    id          BIGSERIAL PRIMARY KEY,
    user_id     UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    kdf_salt    BYTEA NOT NULL,
    kdf_params  TEXT NOT NULL,
    auth_hash   BYTEA NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX password_history_user_idx ON password_history (user_id, id DESC);

-- Amendments of recorded entries and tax master data: who and when in plaintext (like audit_log), the
-- previous and the new version sealed with the company key (AAD revisions:<id>, re-encrypted on rotation).
-- kind is the table of the record (expenses, invoices, ...) or tax_settings; record_id is its id, or the
-- company id for company-wide settings.
CREATE TABLE revisions (
    id          UUID PRIMARY KEY,
    company_id  UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    kind        TEXT NOT NULL,
    record_id   UUID NOT NULL,
    user_id     UUID REFERENCES users(id) ON DELETE SET NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    data        BYTEA NOT NULL
);
CREATE INDEX revisions_record_idx ON revisions (company_id, kind, record_id, created_at);
CREATE INDEX revisions_record_id_idx ON revisions (record_id);
