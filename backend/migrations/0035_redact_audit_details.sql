-- audit_log.details is plaintext: drop business data older versions logged there (docs/SECURITY-MODEL.md).
-- Payment-link amount, WPS file name (starts with the MOHRE employer id), FTA filing reference, mail server host.
UPDATE audit_log SET details = details - '{amount,file,reference,host}'::text[]
WHERE action IN ('payments.link_created', 'payroll.sif_created', 'filing.filed', 'outreach.mailbox_updated')
  AND details ?| '{amount,file,reference,host}'::text[];
