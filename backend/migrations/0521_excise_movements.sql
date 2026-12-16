-- The physical destination and duty attributable to each warehouse apply from the first open day.
-- Keep earlier returns, inventory valuations and the ledger on their original basis.
ALTER TABLE companies ADD COLUMN excise_movements_from date;
UPDATE companies c SET excise_movements_from = greatest(c.books_closed_until, (
    SELECT max(period_end) FROM filings WHERE company_id=c.id AND status IN ('approved','submitted','filed')
)) + 1;
