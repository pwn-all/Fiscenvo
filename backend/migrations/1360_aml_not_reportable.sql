-- A case the company decided not to report, with the reason in its sealed data.
ALTER TABLE aml_cases DROP CONSTRAINT aml_cases_status_check;
ALTER TABLE aml_cases ADD CONSTRAINT aml_cases_status_check
    CHECK (status IN ('open', 'filed', 'cannot_complete', 'not_reportable'));
