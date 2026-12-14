-- Registers of partners/shareholders and beneficial owners (Cabinet Decision 109/2023 Arts. 8, 10, 11).
-- The person is sealed. Dates, kind and the company are plaintext so an as-of export and the retention
-- check do not need the company key. History is a new row; the previous row's ended_on is the change date.

CREATE TABLE registers (
    id UUID PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies (id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('shareholder', 'beneficial')),
    effective_on DATE NOT NULL,
    ended_on DATE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    data BYTEA NOT NULL
);
CREATE INDEX registers_as_of ON registers (company_id, kind, effective_on);

-- Mainland by default. difc, adgm, financial_free_zone and government are outside the filing reminder
-- (Art. 3: financial free zones, and companies wholly owned by the federal or local government).
-- retention_days: at least five years (Art. 11(8), 15(1)); 1825 is the default and the floor.
CREATE TABLE register_settings (
    company_id UUID PRIMARY KEY REFERENCES companies (id) ON DELETE CASCADE,
    jurisdiction TEXT NOT NULL DEFAULT 'mainland',
    retention_days INT NOT NULL DEFAULT 1825
);
