-- Cheques received and issued (docs/BANK.md "Cheques"): direction, status and the cheque's date stay in plaintext for
-- the register's filters and the maturity reminders, which run without the company key; the number, bank, party,
-- amount, the documents it settles and its history are sealed with the company key. A cheque posts through the
-- payments it records on its invoices and bills, so existing records keep their meaning.
CREATE TABLE cheques (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    direction TEXT NOT NULL CHECK (direction IN ('in', 'out')),
    status TEXT NOT NULL,
    cheque_date DATE NOT NULL,
    -- The cheque book an issued cheque's leaf came from.
    book_id UUID,
    -- The day the weekly reminder last counted it.
    reminded_on DATE,
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX cheques_company_date ON cheques (company_id, cheque_date);

-- Cheque books of a bank account: the leaf numbers in plaintext so each is handed out once, in order; the print
-- layout (field positions in millimetres) and the voided leaves sealed.
CREATE TABLE cheque_books (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    account_id UUID NOT NULL,
    first_no BIGINT NOT NULL,
    last_no BIGINT NOT NULL,
    next_no BIGINT NOT NULL,
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CHECK (first_no <= next_no AND next_no <= last_no + 1)
);
CREATE INDEX cheque_books_company ON cheque_books (company_id);

-- Receipt vouchers (RV-) and payment vouchers (PV-), numbered once per payment without gaps (docs/SALES.md "Vouchers").
ALTER TABLE companies ADD COLUMN receipt_voucher_seq BIGINT NOT NULL DEFAULT 0;
ALTER TABLE companies ADD COLUMN payment_voucher_seq BIGINT NOT NULL DEFAULT 0;
