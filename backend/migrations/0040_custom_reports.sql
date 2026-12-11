-- Custom reports and management packs (docs/REPORTS.md). Definitions are sealed with the company key;
-- only ids, the next scheduled day and delivery facts (status, period, recipient count) are plaintext.

CREATE TABLE custom_reports (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX custom_reports_company_idx ON custom_reports(company_id);

CREATE TABLE report_packs (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    -- Plaintext like recurring invoices' next run, so due packs are found without the key.
    next_run DATE NOT NULL,
    data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX report_packs_due_idx ON report_packs(company_id, next_run);

-- Delivery history: never figures, names or addresses.
CREATE TABLE report_pack_deliveries (
    id UUID PRIMARY KEY,
    pack_id UUID NOT NULL REFERENCES report_packs(id) ON DELETE CASCADE,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    trigger TEXT NOT NULL CHECK (trigger IN ('schedule', 'manual')),
    period_start DATE NOT NULL,
    period_end DATE NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('sent', 'partial', 'failed')),
    error TEXT,
    recipients INT NOT NULL,
    by_user UUID REFERENCES users(id) ON DELETE SET NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX report_pack_deliveries_pack_idx ON report_pack_deliveries(pack_id, created_at DESC);
CREATE INDEX report_pack_deliveries_company_idx ON report_pack_deliveries(company_id);
