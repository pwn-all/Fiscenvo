-- Self-billed invoices (docs/E-INVOICING.md "Self-billing"): the tax invoice the company raises as the buyer for a
-- supplier that agreed to it (Executive Regulation of the VAT law, Art. 59(9)). They live with the invoices (same
-- editor, XML and ASP submission) under their own kind, so every sales report, receivable and VAT box that reads
-- invoices leaves them out; the purchase they record is an expense booked when they are issued. Their numbers come
-- from a series of their own. Existing rows and companies are unchanged.
ALTER TABLE invoices DROP CONSTRAINT IF EXISTS invoices_kind_check;
ALTER TABLE invoices ADD CONSTRAINT invoices_kind_check CHECK (kind IN ('invoice', 'credit_note', 'self_billed'));
ALTER TABLE companies ADD COLUMN self_billing_seq BIGINT NOT NULL DEFAULT 0;
