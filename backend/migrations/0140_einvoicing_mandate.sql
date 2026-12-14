-- The e-invoicing mandate as it applies to the company (docs/E-INVOICING.md "Your phase and go-live"): its profile
-- (phase, revenue basis, voluntary adoption, onboarding dates, changes of registered data to report), sealed with the
-- company key. Nothing is backfilled: without a profile the phase follows the books, as before.
ALTER TABLE companies ADD COLUMN einvoicing_enc BYTEA;
-- Where the provider's feed of received e-invoices was read up to (Flick's opaque event cursor, the bridge's `next`),
-- in plaintext like the transmission queue: a provider token, no company data. NULL: from the start.
ALTER TABLE companies ADD COLUMN einvoice_inbound_cursor TEXT;

-- Received e-invoices fetched from the provider (`source` 'asp'), once each by the provider's reference.
ALTER TABLE inbound_invoices DROP CONSTRAINT inbound_invoices_source_check;
ALTER TABLE inbound_invoices ADD CONSTRAINT inbound_invoices_source_check
    CHECK (source IN ('upload', 'inbox', 'supplier', 'asp'));
ALTER TABLE inbound_invoices ADD COLUMN asp_ref TEXT;
CREATE UNIQUE INDEX inbound_invoices_asp_ref ON inbound_invoices (company_id, asp_ref) WHERE asp_ref IS NOT NULL;

-- The last day to issue and transmit an e-invoice that is not transmitted yet (MD 243/2025 Art. 6(4)-(5)), set on
-- issue and cleared once a live provider has it; plaintext so the bell counts late documents without the key.
ALTER TABLE invoices ADD COLUMN einvoice_due DATE;
CREATE INDEX invoices_einvoice_late ON invoices (company_id, einvoice_due) WHERE einvoice_due IS NOT NULL;
