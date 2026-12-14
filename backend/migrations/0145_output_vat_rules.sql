-- Output VAT rules (docs/TAX-FILING.md "Domestic reverse charge"): a reverse-charge supply issued without the buyer's
-- written declarations and its verified registration (Decree-Law Art. 48(4); Cabinet Decisions 127/2024 and 153/2025
-- Art. 2(3)) is refused, or (`warn`) issued and flagged in the VAT return. Plaintext like the other tax settings.
-- Every company starts with the default: documents issued before keep what they are, the VAT return flags them.
ALTER TABLE companies ADD COLUMN rc_declarations TEXT NOT NULL DEFAULT 'refuse'
    CHECK (rc_declarations IN ('refuse', 'warn'));
