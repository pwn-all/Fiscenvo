-- CRM tasks with a time of day (docs/CRM.md): `due_at` is the exact moment a timed task is due. It is
-- plaintext like `due_date` because reminders run without a company key. A timed task keeps `due_date`
-- set to the UAE date of `due_at`, so lists, the date index and imported (date-only) tasks work as before;
-- a date-only task leaves `due_at` empty. Adding a nullable column changes no existing row.
ALTER TABLE crm_tasks ADD COLUMN due_at timestamptz,
    ADD CONSTRAINT crm_tasks_due_at_has_date CHECK (due_at IS NULL OR due_date IS NOT NULL);
