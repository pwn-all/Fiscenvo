-- 0097 preserved returns but missed books already closed without an Excise return. Its
-- checksum is deployed. Recover that boundary without changing more recent closures:
-- the first close/reopen after the switch records the previous date, including NULL.
WITH original AS (
    SELECT c.id, c.books_closed_until, c.excise_half_up_from,
           CASE WHEN change.id IS NULL THEN c.books_closed_until
                ELSE (change.details->>'from')::date END AS closed
    FROM _sqlx_migrations m
    JOIN companies c ON c.created_at <= m.installed_on
    LEFT JOIN LATERAL (
        SELECT a.id, a.details FROM audit_log a
        WHERE a.company_id=c.id AND a.created_at >= m.installed_on
          AND a.action IN ('ledger.books_closed','ledger.books_reopened')
        ORDER BY a.created_at, a.id LIMIT 1
    ) change ON true
    WHERE m.version=97 AND c.books_closed_until IS NOT NULL
), cutoffs AS (
    -- An approval made under the new rule must keep that rule, even inside the old closure.
    SELECT o.id, least(o.closed + 1, o.books_closed_until + 1, (
        SELECT min(f.period_start) FROM filings f
        WHERE f.company_id=o.id AND f.kind='excise'
          AND f.status IN ('approved','submitted','filed')
          AND (o.excise_half_up_from IS NULL OR f.period_end >= o.excise_half_up_from)
    )) AS next_day
    FROM original o WHERE o.closed IS NOT NULL
)
UPDATE companies c SET excise_half_up_from=k.next_day
FROM cutoffs k WHERE c.id=k.id
  AND (c.excise_half_up_from IS NULL OR c.excise_half_up_from<k.next_day);
