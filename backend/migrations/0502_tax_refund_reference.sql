-- A decision or payment keeps its request in the same company's tax account.
-- Check new writes while leaving existing entries intact. Backup restores can
-- insert the two sides in separate batches in the same transaction.
ALTER TABLE tax_account_entries
    ADD CONSTRAINT tax_account_reference UNIQUE (company_id, kind, id),
    ADD CONSTRAINT tax_account_refund_type CHECK (
        (entry IN ('refund_decided', 'refund_paid')) = (refund_id IS NOT NULL)
        AND refund_id IS DISTINCT FROM id
    ) NOT VALID,
    ADD CONSTRAINT tax_account_refund_request FOREIGN KEY (company_id, kind, refund_id)
        REFERENCES tax_account_entries (company_id, kind, id)
        DEFERRABLE INITIALLY DEFERRED NOT VALID;
