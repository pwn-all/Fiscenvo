-- Historical postings are derived again on each read. Keep the rules used through each company's
-- last approved return or closed day, including periods filed by a VAT group representative.
ALTER TABLE companies ADD COLUMN ledger_rules_from date;
UPDATE companies c SET ledger_rules_from = greatest(c.books_closed_until, (
    SELECT max(period_end) FROM filings WHERE company_id=c.id AND status IN ('approved','submitted','filed')
), (
    SELECT max(period_end) FROM vat_group_periods WHERE company_id=c.id
)) + 1;
