-- Corporate Tax: the first Tax Period may be 6 to 18 months (FTA public clarification CTP003). Its
-- dates are calendar metadata like ct_year_end_month, so deadline reminders work without the key.
ALTER TABLE companies ADD COLUMN ct_first_period_start DATE, ADD COLUMN ct_first_period_end DATE;

-- Company Corporate Tax profile (entity type, relief exclusions, opening losses, revenue history),
-- encrypted with the company key.
CREATE TABLE ct_profiles (
    company_id UUID PRIMARY KEY REFERENCES companies(id) ON DELETE CASCADE,
    data BYTEA NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
