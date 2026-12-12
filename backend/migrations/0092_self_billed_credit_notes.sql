-- Self-billed credit notes (docs/E-INVOICING.md "Self-billing"): the tax credit note the company raises as the buyer
-- for a supplier that agreed to it (Executive Regulation of the VAT law, Art. 60(4)). They are self-billed documents
-- with a credit-note reference, so they keep the `self_billed` kind; their numbers come from a series of their own.
-- Existing rows and companies are unchanged.
ALTER TABLE companies ADD COLUMN self_billing_credit_seq BIGINT NOT NULL DEFAULT 0;
