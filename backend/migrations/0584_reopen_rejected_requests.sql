-- Earlier requests were marked received on upload. Reopen only when the company's
-- audit history accounts for every use as a refusal and no submission is pending.
WITH uploads AS (
    SELECT company_id, details->>'link_id' AS link_id, count(*) AS refused
    FROM audit_log
    WHERE action IN ('file.request_upload_refused', 'file.received')
    GROUP BY company_id, details->>'link_id'
    HAVING bool_and(action = 'file.request_upload_refused')
)
UPDATE file_links l SET status = 'open', done_at = NULL, uses = 0
FROM uploads u
WHERE l.kind = 'request' AND l.status = 'received' AND l.uses > 0
  AND l.revoked_at IS NULL AND (l.expires_at IS NULL OR l.expires_at > now())
  AND u.company_id = l.company_id AND u.link_id = l.id::text AND u.refused = l.uses
  AND NOT EXISTS (SELECT 1 FROM file_link_items i WHERE i.link_id = l.id AND i.incoming);
