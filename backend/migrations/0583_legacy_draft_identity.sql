-- The source UUID of a draft in a version 1 JSON backup. It stays with the
-- invoice when issued or trashed. Older imports did not retain this identity.
ALTER TABLE invoices ADD COLUMN legacy_draft_id uuid;
CREATE UNIQUE INDEX invoices_legacy_draft ON invoices (company_id, legacy_draft_id)
    WHERE legacy_draft_id IS NOT NULL;
