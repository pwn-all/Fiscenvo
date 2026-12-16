-- A remote creation and the document or task it produced share one commit.
-- Existing records have no trusted remote identity and keep their original meaning.
ALTER TABLE invoices ADD COLUMN plugin_creation TEXT;
CREATE UNIQUE INDEX invoices_plugin_creation ON invoices (company_id, plugin_creation)
    WHERE plugin_creation IS NOT NULL;
ALTER TABLE crm_tasks ADD COLUMN plugin_creation TEXT;
CREATE UNIQUE INDEX crm_tasks_plugin_creation ON crm_tasks (company_id, plugin_creation)
    WHERE plugin_creation IS NOT NULL;
