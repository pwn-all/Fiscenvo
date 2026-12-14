-- The period-close checklist (docs/LEDGER.md "Closing a period"): own tasks with their assignee and status, and the
-- sign-off, sealed with the company key. The automatic checks are worked out from the books each time, never stored.
CREATE TABLE close_periods (
    id         UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    period_end DATE NOT NULL,
    data       BYTEA NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (company_id, period_end)
);
