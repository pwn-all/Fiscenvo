-- What the recurring run being issued was going to do (issue, send, to whom), sealed with the company key: the schedule may
-- say something else by the time a run that was cut off is finished. Cleared with `issuing`. A run cut off before this has none.
ALTER TABLE recurring_runs ADD COLUMN plan_enc bytea;
