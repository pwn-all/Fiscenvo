-- Record retention (docs/API.md "Trash"): an expense that was ever in the books is never purged from the
-- trash, even when a later edit sent it back for approval before it was deleted. The trigger keeps
-- `ever_booked` monotonic for every writer: it turns true whenever the expense is booked (`approval` NULL)
-- and never back.
ALTER TABLE expenses ADD COLUMN ever_booked BOOLEAN NOT NULL DEFAULT false;

-- Existing rows count as booked unless the audit log shows they were created waiting for approval and
-- were never approved (when in doubt, keep).
UPDATE expenses e SET ever_booked = true
WHERE e.approval IS NULL
   OR NOT EXISTS (SELECT 1 FROM audit_log a WHERE a.company_id = e.company_id AND a.action = 'expense.created'
                  AND a.details->>'expense_id' = e.id::text AND a.details->>'approval' IS NOT NULL)
   OR EXISTS (SELECT 1 FROM audit_log a WHERE a.company_id = e.company_id AND a.action = 'expense.approved'
              AND a.details->>'expense_id' = e.id::text);

CREATE FUNCTION expenses_ever_booked() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    NEW.ever_booked := NEW.ever_booked OR NEW.approval IS NULL;
    IF TG_OP = 'UPDATE' THEN
        NEW.ever_booked := NEW.ever_booked OR OLD.ever_booked;
    END IF;
    RETURN NEW;
END
$$;

CREATE TRIGGER expenses_ever_booked BEFORE INSERT OR UPDATE ON expenses
    FOR EACH ROW EXECUTE FUNCTION expenses_ever_booked();
