-- What a VAT group member keeps of its group's approved returns (docs/TAX-FILING.md "VAT groups"): what each of its
-- purchases recovered and its part of the yearly partial exemption adjustments, sealed with the member's key by the
-- representative's owner approving the return, so the member's own books, purchase screens and later returns follow
-- the group's figures for those periods. Nothing to backfill: periods approved before keep each member's own figures
-- until the group's return is approved again.
ALTER TABLE companies ADD COLUMN vat_group_shares_enc BYTEA;
