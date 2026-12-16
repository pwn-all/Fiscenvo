-- Cabinet Decision 109 of 2023, Article 11(8). An unknown dissolution or
-- liquidation date never starts the statutory retention period.
ALTER TABLE register_settings ADD COLUMN dissolved_on DATE;
