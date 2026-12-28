-- The draft a recurring run is about to issue: its `invoices.updated_at` as the run left it, NULL once issuing it was
-- tried. A run cut off in between is finished by the next visit, only while nobody touched the draft since.
ALTER TABLE recurring_runs ADD COLUMN issuing timestamptz;
