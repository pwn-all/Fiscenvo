-- Evidence for credits arising late under Tax Procedures Law Art. 38(3)-(4).
-- An opening balance recorded without this evidence keeps its original clock.
ALTER TABLE tax_account_entries
    ADD COLUMN arose_on date,
    ADD COLUMN authority_decision boolean,
    ADD CONSTRAINT tax_credit_origin CHECK (
        (arose_on IS NULL OR (entry = 'opening' AND arose_on <= on_date))
        AND (authority_decision IS NOT TRUE OR arose_on IS NOT NULL)
    );
