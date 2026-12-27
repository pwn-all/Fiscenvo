-- Whether every contact was screened against the company's list since it was loaded. Contacts imported before imports
-- screened them, and those an interrupted screening did not reach, are screened at the company's next visit.
ALTER TABLE screening_settings ADD COLUMN screened BOOLEAN NOT NULL DEFAULT false;
