-- A share link's snapshot holds only what its page shows. Links made before that are re-encrypted once under their own key,
-- which needs the company key: by the first automation run of the company (sales::trim_shares).
ALTER TABLE shares ADD COLUMN trim_snapshot BOOLEAN NOT NULL DEFAULT false;
UPDATE shares SET trim_snapshot = true
WHERE doc_kind IN ('invoice', 'quote', 'sales_order', 'delivery_note', 'proforma') AND revoked_at IS NULL AND expires_at > now();
