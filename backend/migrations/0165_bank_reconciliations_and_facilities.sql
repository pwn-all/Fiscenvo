-- Bank reconciliation statements (B078, docs/BANK.md "Reconciliation statements"): signed off as at a statement date,
-- they lock the account's lines up to it until an owner reopens them. The date and status stay in plaintext for that
-- check; the figures and items are sealed with the company key.
CREATE TABLE bank_reconciliations (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    account_id UUID NOT NULL REFERENCES bank_accounts(id) ON DELETE CASCADE,
    statement_date DATE NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('locked', 'reopened')),
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX bank_reconciliations_account ON bank_reconciliations (account_id, statement_date) WHERE status = 'locked';

-- Bank facilities (B082-B084, docs/FACILITIES.md): credit lines, loans, letters of credit and guarantees. The kind,
-- whether it is still open and the day its reminders read (expiry or maturity) stay in plaintext, so the weekly
-- reminder runs without the company key; everything else is sealed.
CREATE TABLE bank_facilities (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('line', 'loan', 'lc', 'guarantee')),
    status TEXT NOT NULL CHECK (status IN ('open', 'closed')),
    expires_on DATE,
    reminded_on DATE,
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX bank_facilities_company ON bank_facilities (company_id, created_at);
CREATE INDEX bank_facilities_due ON bank_facilities (expires_on) WHERE status = 'open';
