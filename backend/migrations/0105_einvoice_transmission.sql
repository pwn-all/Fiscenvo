-- E-invoice transmission (docs/E-INVOICING.md "Transmission"): what the automation run needs without the company
-- key, and the archive of what was handed to the provider. Existing rows keep their meaning: their e-invoice state
-- stays in the sealed document, and these columns fill in the next time that state is recorded.

-- The e-invoice status of the sealed document, and when the automation run acts on it next (a queued document is
-- submitted again, one the provider has not finished with is checked); NULL: nothing to do.
ALTER TABLE invoices
    ADD COLUMN einvoice_status TEXT,
    ADD COLUMN einvoice_next_at TIMESTAMPTZ;
CREATE INDEX invoices_einvoice_due ON invoices (company_id, einvoice_next_at) WHERE einvoice_next_at IS NOT NULL;

-- The exact XML handed to the provider in the live environment and the provider's answers about it, kept for the
-- Tax Procedures Law period and producible on request (MD 243/2025 Art. 11 as replaced by MD 197/2026 Art. 2; MoF
-- E-invoicing Guidelines §5.4). Append-only: nothing updates or deletes a row but key rotation (re-encryption) and
-- deleting the company.
CREATE TABLE einvoice_archive (
    id          UUID PRIMARY KEY,
    company_id  UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    invoice_id  UUID NOT NULL REFERENCES invoices(id) ON DELETE CASCADE,
    -- sent: the XML; status: an answer of the provider; tdd: the Tax Data Document it reported to the FTA.
    kind        TEXT NOT NULL CHECK (kind IN ('sent', 'status', 'tdd')),
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- Sealed with the company key (AAD `einvoice_archive:{id}`).
    data        BYTEA NOT NULL
);
CREATE INDEX einvoice_archive_invoice_idx ON einvoice_archive (invoice_id, created_at);
-- Key rotation, the full backup and deleting a company read a company's rows.
CREATE INDEX einvoice_archive_company_idx ON einvoice_archive (company_id);
