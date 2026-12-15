-- A statement line that took over a notified line under the same id (the bank gave both one id) kept no trace of the
-- pairing: its `alt` stayed empty, so a later notification with its reference and amount could pair with it, and that
-- posting's own statement line was then taken for a duplicate and lost (`bank::pair`). Such a line now keeps its own
-- key as `alt`. They are the lines with the bank's reference, not provisional, that left their import when paired.
UPDATE bank_transactions t SET alt = t.dedupe
WHERE t.alt IS NULL AND t.refkey IS NOT NULL AND t.import_id IS NULL AND NOT t.provisional AND t.voided_at IS NULL
  AND NOT EXISTS (SELECT 1 FROM bank_transactions o WHERE o.account_id = t.account_id AND o.alt = t.dedupe);
