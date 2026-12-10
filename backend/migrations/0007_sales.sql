-- Sales: quotes, recurring invoices, customer email log, share links, reminder settings.
-- Business data is encrypted with the company key (`data`, `key_enc`); plaintext columns hold only
-- what queries need (status, dates, ids).

ALTER TABLE companies ADD COLUMN quote_seq BIGINT NOT NULL DEFAULT 0;

-- Quotes never count as revenue or VAT; `invoice_id` links a converted quote to its invoice.
CREATE TABLE quotes (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    number TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'draft',
    invoice_id UUID,
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (company_id, number)
);
CREATE INDEX quotes_company_idx ON quotes(company_id, created_at DESC);

-- Recurring invoice templates. `next_run` is NULL once the schedule has ended.
CREATE TABLE recurring (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    next_run DATE,
    paused BOOLEAN NOT NULL DEFAULT false,
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX recurring_due_idx ON recurring(company_id, next_run) WHERE NOT paused AND next_run IS NOT NULL;

-- One row per generated invoice; the primary key makes every scheduled run happen at most once.
CREATE TABLE recurring_runs (
    recurring_id UUID NOT NULL REFERENCES recurring(id) ON DELETE CASCADE,
    run_date DATE NOT NULL,
    invoice_id UUID,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (recurring_id, run_date)
);

-- Emails sent to customers (manual sends, recurring sends, payment reminders). A reminder `stage`
-- is sent at most once per document.
CREATE TABLE sales_emails (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    doc_kind TEXT NOT NULL,
    doc_id UUID NOT NULL,
    stage TEXT,
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX sales_emails_doc_idx ON sales_emails(company_id, doc_id, created_at DESC);
CREATE UNIQUE INDEX sales_emails_stage_idx ON sales_emails(doc_id, stage) WHERE stage IS NOT NULL;

-- Public share links. `blob` is the document snapshot encrypted with the link key (AES-256-GCM),
-- which only travels in the URL fragment; `key_enc` keeps that key sealed with the company key so
-- members and automation can send the link again. The server alone can read neither.
CREATE TABLE shares (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    doc_kind TEXT NOT NULL,
    doc_id UUID NOT NULL,
    nonce BYTEA NOT NULL,
    blob BYTEA NOT NULL,
    key_enc BYTEA NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL,
    revoked_at TIMESTAMPTZ,
    views INTEGER NOT NULL DEFAULT 0,
    last_viewed_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX shares_doc_idx ON shares(company_id, doc_id);

-- Per-company sales settings (payment reminders), encrypted.
CREATE TABLE sales_settings (
    company_id UUID PRIMARY KEY REFERENCES companies(id) ON DELETE CASCADE,
    data BYTEA NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
