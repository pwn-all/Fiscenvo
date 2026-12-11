-- Point of sale (docs/POS.md). A sale is an ordinary invoice issued through the invoice engine and a refund
-- a credit note; these tables only add which register session took the money, the change handed back, the
-- drawer's float, cash in and out and the count at closing. Settings, session figures and tenders are sealed
-- with the company key; plaintext holds ids, status, numbers and timestamps.

-- Cashier: sees no books, sells (and, when the owner allows it, refunds) at the POS, nothing else. The
-- constraints keep the `employee` role of 0055_expense_claims.sql.
ALTER TABLE memberships DROP CONSTRAINT IF EXISTS memberships_role_check;
ALTER TABLE memberships ADD CONSTRAINT memberships_role_check
    CHECK (role IN ('owner', 'admin', 'accountant', 'viewer', 'cashier', 'employee'));
ALTER TABLE invitations DROP CONSTRAINT IF EXISTS invitations_role_check;
ALTER TABLE invitations ADD CONSTRAINT invitations_role_check
    CHECK (role IN ('admin', 'accountant', 'viewer', 'cashier', 'employee'));

-- POS receipts have their own gapless series (Executive Regulation Art. 59(1)(d)); sessions are numbered too.
ALTER TABLE companies ADD COLUMN pos_seq BIGINT NOT NULL DEFAULT 0;
ALTER TABLE companies ADD COLUMN pos_session_seq BIGINT NOT NULL DEFAULT 0;

CREATE TABLE pos_settings (
    company_id UUID PRIMARY KEY REFERENCES companies(id) ON DELETE CASCADE,
    data BYTEA NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE pos_sessions (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    user_id UUID REFERENCES users(id) ON DELETE SET NULL,
    number BIGINT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('open', 'closed')),
    data BYTEA NOT NULL,
    opened_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    closed_at TIMESTAMPTZ,
    UNIQUE (company_id, number)
);
-- One open drawer per member.
CREATE UNIQUE INDEX pos_sessions_open_idx ON pos_sessions(company_id, user_id) WHERE status = 'open';

CREATE TABLE pos_sales (
    invoice_id UUID PRIMARY KEY REFERENCES invoices(id) ON DELETE CASCADE,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    session_id UUID NOT NULL REFERENCES pos_sessions(id) ON DELETE CASCADE,
    -- A refund: the sale it returns (the credit note is invoice_id).
    refund_of UUID REFERENCES invoices(id) ON DELETE CASCADE,
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX pos_sales_session_idx ON pos_sales(session_id);
CREATE INDEX pos_sales_refund_idx ON pos_sales(refund_of) WHERE refund_of IS NOT NULL;
