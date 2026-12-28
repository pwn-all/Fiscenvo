-- How far the screening of everybody got, so that an interrupted one goes on from there (the contacts are gone through by id).
ALTER TABLE screening_settings ADD COLUMN screened_to UUID;
-- Names are compared without their punctuation: everybody once more, at the company's next visit.
UPDATE screening_settings SET screened = false;
