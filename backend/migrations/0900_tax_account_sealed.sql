-- What a company owes the FTA is business data: the amount and the reference of an entry are sealed with the company key
-- in `data`. Entries made before that are sealed by the company's next visit with its key (tax_account::seal_existing);
-- until then their amounts stay in the old columns, which are empty from then on.
ALTER TABLE tax_account_entries
    ALTER COLUMN amount DROP NOT NULL,
    ADD COLUMN data BYTEA,
    -- For the daily reminders, which run without the company key: when a return or disclosure was settled (none: it is
    -- still owed), and until when what is left of the entry's credit can be claimed (none: no credit is left).
    ADD COLUMN settled_on DATE,
    ADD COLUMN credit_until DATE,
    ADD CONSTRAINT tax_account_sealed CHECK (
        CASE WHEN data IS NULL THEN amount IS NOT NULL ELSE amount IS NULL AND reference IS NULL END
    );
