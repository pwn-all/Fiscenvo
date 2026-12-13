-- Excise on one unit rounds half away from zero to four decimals, like VAT (RD Appendix 2: "simple arithmetic
-- rules"; docs/EXCISE.md "Rates"). Excise returns already approved, submitted or filed were made with midpoint-to-even
-- rounding: the movements of each company up to the end of its last such period keep it, so their figures and their
-- ledger never move. NULL: half away from zero throughout.
ALTER TABLE companies ADD COLUMN excise_half_up_from DATE;
UPDATE companies c SET excise_half_up_from = f.next
FROM (
    SELECT company_id, max(period_end) + 1 AS next FROM filings
    WHERE kind = 'excise' AND status IN ('approved', 'submitted', 'filed')
    GROUP BY company_id
) f
WHERE f.company_id = c.id;
