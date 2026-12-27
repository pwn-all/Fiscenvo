-- A share link's snapshot carries only what its page shows of the seller too (sales::seller_shown), so every live link is
-- made again once by the company's next automation run. Until then its page answers that it is being updated.
UPDATE shares SET trim_snapshot = true
WHERE doc_kind IN ('invoice', 'quote', 'sales_order', 'delivery_note', 'proforma') AND revoked_at IS NULL AND expires_at > now();
