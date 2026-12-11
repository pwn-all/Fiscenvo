-- Employee expense claims (docs/EXPENSE-CLAIMS.md): a member's out-of-pocket receipts, approved by an
-- admin or the owner, booked as expenses owed to the employee (2210) and reimbursed by a matched bank
-- payment or with a payroll run. Receipts and decisions are encrypted with the company key; plaintext
-- columns hold only what queries need: the number, status, claimant and the payroll run it is paid with.
ALTER TABLE companies ADD COLUMN claim_seq BIGINT NOT NULL DEFAULT 0;

CREATE TABLE expense_claims (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    number TEXT NOT NULL,
    claimant UUID REFERENCES users(id) ON DELETE SET NULL,
    status TEXT NOT NULL DEFAULT 'draft'
        CHECK (status IN ('draft', 'submitted', 'rejected', 'approved', 'reimbursed')),
    -- Reimbursed with this payroll run once it is paid; a deleted or replaced draft run lets go of it.
    payroll_run_id UUID REFERENCES payroll_runs(id) ON DELETE SET NULL,
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (company_id, number)
);
CREATE INDEX expense_claims_company_idx ON expense_claims(company_id, status);
CREATE INDEX expense_claims_run_idx ON expense_claims(payroll_run_id) WHERE payroll_run_id IS NOT NULL;

-- One row per receipt. The photo moves to the booked expense on approval (`expense_id`).
CREATE TABLE expense_claim_receipts (
    id UUID PRIMARY KEY,
    claim_id UUID NOT NULL REFERENCES expense_claims(id) ON DELETE CASCADE,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    data BYTEA NOT NULL,
    file_enc BYTEA,
    file_type TEXT,
    expense_id UUID REFERENCES expenses(id) ON DELETE SET NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX expense_claim_receipts_claim_idx ON expense_claim_receipts(claim_id, created_at);

-- The `employee` role, below viewer: members who only submit their own expense claims (the server
-- refuses them every other company route; docs/SECURITY-MODEL.md). Owners and admins invite them.
ALTER TABLE memberships DROP CONSTRAINT memberships_role_check,
    ADD CONSTRAINT memberships_role_check CHECK (role IN ('owner', 'admin', 'accountant', 'viewer', 'employee'));
ALTER TABLE invitations DROP CONSTRAINT invitations_role_check,
    ADD CONSTRAINT invitations_role_check CHECK (role IN ('admin', 'accountant', 'viewer', 'employee'));
