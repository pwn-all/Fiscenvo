-- Phase 3: mandatory 30-day trash and the document inbox.

ALTER TABLE customers ADD COLUMN deleted_at TIMESTAMPTZ, ADD COLUMN deleted_by UUID REFERENCES users(id) ON DELETE SET NULL;
ALTER TABLE invoices  ADD COLUMN deleted_at TIMESTAMPTZ, ADD COLUMN deleted_by UUID REFERENCES users(id) ON DELETE SET NULL;
ALTER TABLE expenses  ADD COLUMN deleted_at TIMESTAMPTZ, ADD COLUMN deleted_by UUID REFERENCES users(id) ON DELETE SET NULL;

CREATE TABLE documents (
    id          UUID PRIMARY KEY,
    company_id  UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    status      TEXT NOT NULL CHECK (status IN ('new', 'parsed', 'failed', 'converted')),
    mime        TEXT NOT NULL,
    size        INT NOT NULL,
    file_enc    BYTEA NOT NULL,                -- the uploaded file, encrypted with the company key
    data        BYTEA NOT NULL,                -- encrypted: filename, uploader, AI result, linked expense
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    deleted_at  TIMESTAMPTZ,
    deleted_by  UUID REFERENCES users(id) ON DELETE SET NULL
);
CREATE INDEX documents_company_idx ON documents(company_id, created_at DESC);
