-- A member of a VAT group may claim relief for a day long past, and the representative's amounts are sealed with a key the
-- member does not have: the days on which an assessed return turned settled, owed again, settled… (nothing owed at the end
-- of a day: an odd number of them up to it). Returns assessed before this get them by the company's next visit with its key
-- (tax_account::seal_existing); until then `settled_on` answers.
ALTER TABLE tax_account_entries ADD COLUMN settled_changes DATE[];
