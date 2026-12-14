-- Recurring bills and journals beside recurring invoices (B090; docs/PURCHASING.md "Recurring bills", docs/LEDGER.md
-- "Recurring journals"). The schedule's kind is plaintext, so each area lists its own; every existing schedule makes
-- invoices. A run's document stays in `recurring_runs.invoice_id` whatever it is (an invoice, a purchase, a journal).
ALTER TABLE recurring ADD COLUMN kind TEXT NOT NULL DEFAULT 'invoice' CHECK (kind IN ('invoice', 'bill', 'journal'));

-- An expected bill: a recurring bill made before the supplier's invoice arrives. Out of the books (like one waiting for
-- approval) until the supplier's invoice confirms it or its e-invoice replaces it. No existing purchase is one.
ALTER TABLE expenses DROP CONSTRAINT expenses_approval_check;
ALTER TABLE expenses ADD CONSTRAINT expenses_approval_check CHECK (approval IN ('pending', 'rejected', 'expected'));
