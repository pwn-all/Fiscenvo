-- As migration 0540, for the posting rules that came after it (`ledger::Rules::credited`): each company keeps what was in
-- force for the days its books are closed or its returns approved now.
ALTER TABLE companies ADD COLUMN ledger_rules2_from date;
UPDATE companies c SET ledger_rules2_from = greatest(c.books_closed_until, (
    SELECT max(period_end) FROM filings WHERE company_id=c.id AND status IN ('approved','submitted','filed')
), (
    SELECT max(period_end) FROM vat_group_periods WHERE company_id=c.id
)) + 1;
