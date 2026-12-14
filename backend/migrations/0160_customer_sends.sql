-- Receivables follow-up (docs/STATEMENTS.md): what went to a customer (statements, payment reminders, WhatsApp sends)
-- is on its timeline. The customer of each logged send, kept beside the document it was about; rows logged before
-- this have none and stay off the timeline.
ALTER TABLE sales_emails ADD COLUMN customer_id UUID;
CREATE INDEX sales_emails_customer_idx ON sales_emails (company_id, customer_id, created_at DESC)
    WHERE customer_id IS NOT NULL;
