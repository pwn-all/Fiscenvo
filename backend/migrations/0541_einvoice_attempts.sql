-- Seal each version before its first live submission, including XML refused immediately.
-- Existing sent copies and provider answers remain immutable.
ALTER TABLE einvoice_archive
    DROP CONSTRAINT einvoice_archive_kind_check,
    ADD CONSTRAINT einvoice_archive_kind_check CHECK (kind IN ('attempt', 'sent', 'status', 'tdd'));
