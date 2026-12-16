-- Prior returns used expenses.date for both legs. Only index a separate, earlier liability on new entries.
ALTER TABLE expenses ADD COLUMN liability_on date;
CREATE INDEX expenses_liability ON expenses (company_id, liability_on)
    WHERE liability_on IS NOT NULL AND deleted_at IS NULL;
