-- Bank notifications (docs/BANK-CONNECTORS.md "Bank notifications"): a line the bank announced before its
-- statement is kept as provisional, and paired one to one with the statement's line when that arrives.
-- `refkey`: sha256 over the account's salt, the feed, the bank's reference of the posting and the amount (it
-- reveals nothing without the salt, which is sealed in the account). `alt`: once paired, the other source's
-- duplicate key, so neither comes in twice. Existing lines have neither and are not provisional.
ALTER TABLE bank_transactions
    ADD COLUMN refkey BYTEA,
    ADD COLUMN alt BYTEA,
    ADD COLUMN provisional BOOLEAN NOT NULL DEFAULT false;
CREATE INDEX bank_transactions_refkey ON bank_transactions (account_id, refkey) WHERE refkey IS NOT NULL;
CREATE UNIQUE INDEX bank_transactions_alt ON bank_transactions (account_id, alt) WHERE alt IS NOT NULL;
