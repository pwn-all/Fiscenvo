-- Phase 2: expenses (input VAT), VAT/CT filings workflow, email reminders, password reset, AI settings.

-- Compliance calendar is plaintext metadata so reminders can be scheduled without decrypting anything.
ALTER TABLE companies
    ADD COLUMN vat_period_months       INT CHECK (vat_period_months IN (1, 3)),
    ADD COLUMN vat_first_period_start  DATE,
    ADD COLUMN ct_year_end_month       INT CHECK (ct_year_end_month BETWEEN 1 AND 12),
    ADD COLUMN reminders               BOOLEAN NOT NULL DEFAULT true,
    ADD COLUMN filing_enc              BYTEA,  -- encrypted filing-integrator settings
    ADD COLUMN ai_enc                  BYTEA;  -- encrypted AI provider settings

CREATE TABLE expenses (
    id               UUID PRIMARY KEY,
    company_id       UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    date             DATE NOT NULL,              -- tax date, needed for period queries and locks
    data             BYTEA NOT NULL,
    attachment_enc   BYTEA,
    attachment_type  TEXT,
    created_at       TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at       TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX expenses_company_date_idx ON expenses(company_id, date);

CREATE TABLE filings (
    company_id    UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    kind          TEXT NOT NULL CHECK (kind IN ('vat', 'ct')),
    period_start  DATE NOT NULL,
    period_end    DATE NOT NULL,
    due_date      DATE NOT NULL,
    status        TEXT NOT NULL CHECK (status IN ('open', 'in_review', 'approved', 'submitted', 'filed')),
    data          BYTEA NOT NULL,               -- encrypted workflow state, snapshot and filing record
    updated_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (company_id, kind, period_start)
);

CREATE TABLE password_resets (
    token_hash  BYTEA PRIMARY KEY,
    user_id     UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    expires_at  TIMESTAMPTZ NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE reminder_log (
    company_id    UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    kind          TEXT NOT NULL,
    period_start  DATE NOT NULL,
    stage         TEXT NOT NULL,
    sent_at       TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (company_id, kind, period_start, stage)
);
