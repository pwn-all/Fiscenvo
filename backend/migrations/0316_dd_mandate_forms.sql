-- A direct-debit mandate's signed form in Files, as a plaintext id beside the sealed record (docs/DIRECT-DEBITS.md):
-- the trash purge holds no company key, and it must never delete the payer's authorisation.
ALTER TABLE dd_mandates ADD COLUMN form_file_id UUID;
-- Mandates recorded before carry their form in the sealed record only: the next visit of a member fills the id in
-- (`direct_debits::index_forms`), and until then nothing in that company's trash is purged.
ALTER TABLE dd_mandates ADD COLUMN form_indexed BOOLEAN NOT NULL DEFAULT false;
ALTER TABLE dd_mandates ALTER COLUMN form_indexed SET DEFAULT true;
