-- Bank accounts, imported statement lines and reconciliation rules.
-- Business data is encrypted with the company key; only what queries need stays in plaintext:
-- the account, the booking date, the reconciliation status and a salted duplicate-detection hash.

CREATE TABLE bank_accounts (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX bank_accounts_company_idx ON bank_accounts(company_id);

CREATE TABLE bank_imports (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    account_id UUID NOT NULL REFERENCES bank_accounts(id) ON DELETE CASCADE,
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX bank_imports_account_idx ON bank_imports(account_id, created_at DESC);

CREATE TABLE bank_transactions (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    account_id UUID NOT NULL REFERENCES bank_accounts(id) ON DELETE CASCADE,
    import_id UUID REFERENCES bank_imports(id) ON DELETE CASCADE,
    date DATE NOT NULL,
    status TEXT NOT NULL DEFAULT 'unmatched' CHECK (status IN ('unmatched', 'matched', 'categorised', 'ignored')),
    -- sha256(account salt || canonical line): the salt lives in the encrypted account, so the hash
    -- reveals nothing about amounts or descriptions.
    dedupe BYTEA NOT NULL,
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (account_id, dedupe)
);
CREATE INDEX bank_transactions_account_idx ON bank_transactions(company_id, account_id, date DESC);
CREATE INDEX bank_transactions_status_idx ON bank_transactions(company_id, status);

CREATE TABLE bank_rules (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX bank_rules_company_idx ON bank_rules(company_id);
