-- Each acquisition of a job lease gets its own owner: a worker whose lease expired and was taken over
-- can no longer release (delete) its successor's. Rows of older instances keep NULL until they expire.
ALTER TABLE job_leases ADD COLUMN owner UUID;
