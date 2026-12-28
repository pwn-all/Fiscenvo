-- Every name of a listed person or entity (its aliases, the original script) and all its dates of birth, as ranges of
-- days. A list loaded before they were read stays in use without them (`complete` false) until it is loaded again.
ALTER TABLE sanctions_lists ADD COLUMN complete BOOLEAN NOT NULL DEFAULT false;
ALTER TABLE sanctions_entries ADD COLUMN aliases JSONB NOT NULL DEFAULT '[]', ADD COLUMN born JSONB NOT NULL DEFAULT '[]';
-- Customers are screened by their legal names too: everybody once more, at the company's next visit.
UPDATE screening_settings SET screened = false;
