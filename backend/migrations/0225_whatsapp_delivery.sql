-- Signed status callbacks arrive without a member's key. Store only a one-way
-- message lookup and delivery state alongside the existing send metadata.
ALTER TABLE sales_emails ADD COLUMN wa_hash bytea, ADD COLUMN wa_status text;
CREATE INDEX sales_emails_wa ON sales_emails(company_id, wa_hash) WHERE wa_hash IS NOT NULL;
