-- The changes the FTA made to the length or the months of the VAT periods (Executive Regulation Art. 62(2)-(3)), each
-- with its first day. The periods before it keep the calendar they had.
ALTER TABLE companies ADD COLUMN vat_changes jsonb NOT NULL DEFAULT '[]'::jsonb
    CHECK (jsonb_typeof(vat_changes) = 'array');
