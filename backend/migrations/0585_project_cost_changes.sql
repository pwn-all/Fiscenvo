-- A released allocation keeps its identity after a purchase correction. A draft can
-- only reclaim a line that has kept its position, project and AED net.
ALTER TABLE project_expense_billings ADD COLUMN invalidated_at TIMESTAMPTZ;
