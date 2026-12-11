-- The first-setup checklist (docs/OPERATIONS.md "First setup"): the steps an owner or admin marked done or
-- skipped, and whether the dashboard reminder was dismissed, e.g. {"steps": {"phone": "skipped"},
-- "dismissed": false}. Step names and states only, nothing about the company itself, so it is not sealed:
-- whether a service is configured already shows from its own (sealed) column being set. Existing companies
-- get an empty checklist.
ALTER TABLE companies ADD COLUMN setup JSONB NOT NULL DEFAULT '{}'::jsonb;
