-- When a plugin's background job last failed (docs/PLUGINS.md "Background work").
ALTER TABLE plugin_jobs ADD COLUMN error_at TIMESTAMPTZ;
CREATE INDEX plugin_jobs_errors_idx ON plugin_jobs (install_id) WHERE last_error IS NOT NULL;
