-- "Close the books up to" date (docs/LEDGER.md "Closing the books"): nothing dated on or before it can be added,
-- changed or deleted, as in a filed VAT period. Plaintext, like the filed periods it joins, because the period
-- lock is checked before a company key is at hand; it is a date, nothing about the company's business. NULL (all
-- existing companies) means the books are not closed.
ALTER TABLE companies ADD COLUMN books_closed_until DATE;
