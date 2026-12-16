-- The days a VAT group's filed return reported for its representative too, marked (docs/TAX-FILING.md "VAT groups"):
-- with its members' rows, every company's days in its group outlive the registration, which a restore leaves out
-- (docs/BACKUP.md), so its tax years still end where its membership did (Executive Regulation Art. 55(4)(b)-(c)). The
-- representative's own returns report its rows' days; a member's the days its rows leave (`vat_group::Membership`).
ALTER TABLE vat_group_periods ADD COLUMN representative boolean NOT NULL DEFAULT false;

-- Group returns filed before: filing one recorded its representative and period in each member's audit trail.
INSERT INTO vat_group_periods (company_id, period_start, period_end, representative)
SELECT DISTINCT f.company_id, f.period_start, f.period_end, true
FROM filings f
JOIN audit_log a ON a.action = 'vat_group.filed'
    AND a.details->>'representative' = f.company_id::text
    AND a.details->>'period_start' = f.period_start::text
WHERE f.kind = 'vat' AND f.status = 'filed'
ON CONFLICT DO NOTHING;
