-- Virtual accounts (docs/VIRTUAL-ACCOUNTS.md): an IBAN per customer at the company's bank, opened through the bank
-- bridge. `data` is sealed with the company key: the number, the IBAN, the app bank account it pays into and the
-- references of its statement lines. One live virtual account (pending, active or closing) per customer.
CREATE TABLE virtual_accounts (
    id          uuid PRIMARY KEY,
    company_id  uuid NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    -- Its customer: purged with it (close it at the bank first).
    customer_id uuid NOT NULL REFERENCES customers(id) ON DELETE CASCADE,
    status      text NOT NULL CHECK (status IN ('pending', 'active', 'closing', 'rejected', 'closed')),
    created_by  uuid REFERENCES users(id) ON DELETE SET NULL,
    created_at  timestamptz NOT NULL DEFAULT now(),
    updated_at  timestamptz NOT NULL DEFAULT now(),
    data        bytea NOT NULL
);
CREATE UNIQUE INDEX virtual_accounts_live_idx ON virtual_accounts (company_id, customer_id)
    WHERE status IN ('pending', 'active', 'closing');
CREATE INDEX virtual_accounts_company_idx ON virtual_accounts (company_id, customer_id, created_at);
