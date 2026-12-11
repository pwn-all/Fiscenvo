-- Record retention for bank lines (docs/API.md "Trash"): undoing an import no longer deletes the lines of it
-- that have an amendment history (they were reconciled, categorised or ignored at some point). They stay,
-- voided at `voided_at`, out of lists, balances and matching, with that history. Nullable: existing lines
-- are unchanged.
ALTER TABLE bank_transactions ADD COLUMN voided_at TIMESTAMPTZ;
