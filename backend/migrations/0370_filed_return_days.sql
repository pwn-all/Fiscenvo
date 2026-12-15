-- The days a filed VAT return reported when fewer than its period: a VAT group member's own return of a period it
-- joined or left within, on a day the FTA set (docs/TAX-FILING.md "VAT groups"). Kept with the return, so the period lock
-- it closes no longer depends on the group's registration (which a restored company has not).
ALTER TABLE filings ADD COLUMN reported_from date, ADD COLUMN reported_until date;

-- Filed returns keep the days the lock gave them from the registration until now.
UPDATE filings f SET
    reported_from = CASE WHEN c.vat_group_until >= f.period_start AND c.vat_group_until < f.period_end
                         THEN c.vat_group_until + 1 END,
    reported_until = CASE WHEN c.vat_group_from > f.period_start AND c.vat_group_from <= f.period_end
                          THEN c.vat_group_from - 1 END
FROM companies c
WHERE c.id = f.company_id AND f.kind = 'vat' AND f.status = 'filed'
  AND ((c.vat_group_until >= f.period_start AND c.vat_group_until < f.period_end)
       OR (c.vat_group_from > f.period_start AND c.vat_group_from <= f.period_end));
