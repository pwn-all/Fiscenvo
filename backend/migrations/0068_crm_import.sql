-- Importing a CRM from another app (docs/CRM-IMPORT.md): files are mapped in the browser and sent in one
-- request; API connections (HubSpot, Pipedrive, Freshsales, Bitrix24, Kommo, Salesforce) read the other
-- app in the background into one row per connection. `data` is sealed with the company key and holds the
-- token or OAuth credentials (deleted once the import is done or fails) and the data read. Rows expire
-- after 24 hours. What was imported is remembered in `migration_records` (source `crm:<app>`), so a
-- second run brings nothing twice. New table only: nothing existing changes.
CREATE TABLE crm_imports (
    id          uuid PRIMARY KEY,
    company_id  uuid NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    user_id     uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    source      text NOT NULL,
    status      text NOT NULL CHECK (status IN ('connecting', 'fetching', 'ready', 'done', 'failed')),
    state_hash  bytea,
    data        bytea NOT NULL,
    expires_at  timestamptz NOT NULL,
    created_at  timestamptz NOT NULL DEFAULT now(),
    updated_at  timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX crm_imports_company_idx ON crm_imports (company_id);
CREATE UNIQUE INDEX crm_imports_state_idx ON crm_imports (state_hash) WHERE state_hash IS NOT NULL;
