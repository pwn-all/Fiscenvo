-- A bank account's reconciliation statements (signed off or reopened) are supporting records kept under Cabinet
-- Decision 74/2023 Arts. 2-3: the database refuses to delete an account that has them, as the app does
-- (`bank::delete_account`, `409 lines_kept`). NO ACTION, not RESTRICT: it is checked at the end of the statement, so
-- deleting the whole company still removes both through their company's cascade.
ALTER TABLE bank_reconciliations
    DROP CONSTRAINT bank_reconciliations_account_id_fkey,
    ADD CONSTRAINT bank_reconciliations_account_id_fkey FOREIGN KEY (account_id) REFERENCES bank_accounts (id);
