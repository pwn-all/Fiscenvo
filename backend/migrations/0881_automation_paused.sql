-- A company restored from a backup issues and sends nothing on its own until an owner or admin resumes it: the company
-- the backup came from may still be in use.
ALTER TABLE companies ADD COLUMN automation_paused BOOLEAN NOT NULL DEFAULT false;
