-- Custom fields and automation rules (docs/CUSTOMIZATION.md). Field values live inside each record's sealed
-- document; only the definitions, the rules, their queue, run log and bell notices need tables.

-- The company's field definitions: one sealed document per company (AAD custom_fields:<company id>).
CREATE TABLE custom_fields (
    company_id UUID PRIMARY KEY REFERENCES companies(id) ON DELETE CASCADE,
    data BYTEA NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- "When <event> [and <conditions>] then <actions>". The object and event are plaintext (like a webhook
-- endpoint's events) so a change queues work only when a rule listens; name, conditions and actions are sealed.
CREATE TABLE automation_rules (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    -- The member whose authority the rule runs with (role and access per area, as of each run).
    created_by UUID REFERENCES users(id) ON DELETE SET NULL,
    object TEXT NOT NULL,
    event TEXT NOT NULL,
    active BOOLEAN NOT NULL DEFAULT true,
    -- Scheduled and time-based rules (daily, weekly, overdue, below reorder): the next day they run.
    next_run DATE,
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX automation_rules_listen ON automation_rules (company_id, object, event) WHERE active;

-- Changes waiting for the next automation run (identifiers only). `fields`: keys of the custom fields that
-- changed; `chain`: the rules whose actions caused the change (loop guard).
CREATE TABLE automation_events (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    object TEXT NOT NULL,
    record_id UUID NOT NULL,
    event TEXT NOT NULL,
    fields TEXT[] NOT NULL DEFAULT '{}',
    chain UUID[] NOT NULL DEFAULT '{}',
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX automation_events_company ON automation_events (company_id, created_at);

-- Every run: rule, record, outcome. No names, amounts or addresses.
CREATE TABLE automation_runs (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    rule_id UUID NOT NULL REFERENCES automation_rules(id) ON DELETE CASCADE,
    record_id UUID,
    trigger TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('ok', 'failed', 'skipped')),
    error TEXT,
    actions INT NOT NULL DEFAULT 0,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX automation_runs_rule ON automation_runs (rule_id, created_at DESC);
CREATE INDEX automation_runs_company ON automation_runs (company_id, created_at);

-- "Notify members in the bell": one sealed line per member.
CREATE TABLE automation_notices (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    rule_id UUID REFERENCES automation_rules(id) ON DELETE SET NULL,
    object TEXT NOT NULL,
    record_id UUID,
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX automation_notices_member ON automation_notices (company_id, user_id, created_at DESC);
