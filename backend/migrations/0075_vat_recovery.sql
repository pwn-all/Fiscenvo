-- Input tax apportionment settings (docs/TAX-FILING.md "Partial exemption"): whether the company makes exempt
-- supplies and any FTA-approved special recovery percentage with its reference. Sealed with the company key like the
-- other company settings; NULL (all existing companies) means no exempt supplies and the standard method.
ALTER TABLE companies ADD COLUMN vat_recovery_enc BYTEA;
