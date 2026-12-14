-- VAT return core (docs/TAX-FILING.md): the official holiday calendar of statutory deadlines, the filing counter that
-- serialises marking a return filed with writes into its period, and the Tax Refunds for Tourists Scheme setting.

-- Official holidays of the Federal Government. A Business Day is "any day of the week, except weekends and official
-- holidays of the Federal Government" (VAT Executive Regulation Art. 1; Ministerial Decision 243/2025 Art. 1), and a
-- return or payment due on a day that is not one is due on the first business day after it (FTA VAT Returns User
-- Guide 2.1). Server-wide public data kept by the operator: later migrations, or SQL, add the coming years. An Islamic
-- holiday follows the moon sighting: `confirmed` stays false until its date is announced.
CREATE TABLE public_holidays (
    day        DATE PRIMARY KEY,
    name       TEXT NOT NULL,
    source     TEXT NOT NULL,
    confirmed  BOOLEAN NOT NULL DEFAULT true
);

-- A company's corrections of that list for its own deadlines (owner or admin, Settings → Tax & filing): a holiday
-- announced before the operator updated the server (`holiday`), or an expected date that was not one (`NOT holiday`).
-- Plaintext like the tax calendar: due dates are worked out by the reminder job, which holds no company key.
CREATE TABLE company_holidays (
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    day        DATE NOT NULL,
    name       TEXT NOT NULL,
    holiday    BOOLEAN NOT NULL,
    PRIMARY KEY (company_id, day)
);

-- Cabinet Resolution 27/2024 Art. 1 (New Year, Eid Al Fitr 1-3 Shawwal, Arafah Day, Eid Al Adha 10-12 Dhu Al Hijjah,
-- Hijri New Year, the Prophet's birthday, National Day 2-3 December; Art. 2 lets the Cabinet move all but the Eids to
-- the start or end of the week), as the Federal Authority for Government Human Resources (FAHR) announced them for
-- ministries and federal entities (which in 2026 added 4 December to National Day). 2027: the fixed dates, and the
-- expected Islamic ones (Umm al-Qura, 1448-1449 AH).
INSERT INTO public_holidays (day, name, source, confirmed) VALUES
    ('2026-01-01', 'New Year''s Day', 'Cabinet Resolution 27/2024', true),
    ('2026-03-19', 'Eid Al Fitr', 'FAHR circular 2/2026', true),
    ('2026-03-20', 'Eid Al Fitr', 'FAHR circular 2/2026', true),
    ('2026-03-21', 'Eid Al Fitr', 'FAHR circular 2/2026', true),
    ('2026-03-22', 'Eid Al Fitr', 'FAHR circular 2/2026', true),
    ('2026-05-25', 'Arafah Day and Eid Al Adha', 'FAHR, 12 May 2026', true),
    ('2026-05-26', 'Arafah Day and Eid Al Adha', 'FAHR, 12 May 2026', true),
    ('2026-05-27', 'Arafah Day and Eid Al Adha', 'FAHR, 12 May 2026', true),
    ('2026-05-28', 'Arafah Day and Eid Al Adha', 'FAHR, 12 May 2026', true),
    ('2026-05-29', 'Arafah Day and Eid Al Adha', 'FAHR, 12 May 2026', true),
    ('2026-06-15', 'Hijri New Year', 'Cabinet, 3 June 2026', true),
    ('2026-08-28', 'Prophet''s Birthday', 'FAHR circular 11/2026', true),
    ('2026-12-02', 'National Day', 'Cabinet Resolution 27/2024', true),
    ('2026-12-03', 'National Day', 'Cabinet Resolution 27/2024', true),
    ('2026-12-04', 'National Day (federal government)', 'FAHR, 13 November 2026', true),
    ('2027-01-01', 'New Year''s Day', 'Cabinet Resolution 27/2024', true),
    ('2027-03-09', 'Eid Al Fitr', 'expected', false),
    ('2027-03-10', 'Eid Al Fitr', 'expected', false),
    ('2027-03-11', 'Eid Al Fitr', 'expected', false),
    ('2027-05-15', 'Arafah Day', 'expected', false),
    ('2027-05-16', 'Eid Al Adha', 'expected', false),
    ('2027-05-17', 'Eid Al Adha', 'expected', false),
    ('2027-05-18', 'Eid Al Adha', 'expected', false),
    ('2027-06-06', 'Hijri New Year', 'expected', false),
    ('2027-08-14', 'Prophet''s Birthday', 'expected', false),
    ('2027-12-02', 'National Day', 'Cabinet Resolution 27/2024', true),
    ('2027-12-03', 'National Day', 'Cabinet Resolution 27/2024', true);

-- How many VAT and Excise returns were marked filed: marking one filed takes the company row FOR UPDATE and adds one,
-- and a write that checked the period lock before refuses to commit once it changed (CompanyCtx::begin).
ALTER TABLE companies ADD COLUMN filed_seq BIGINT NOT NULL DEFAULT 0;

-- The company refunds VAT to tourists under the scheme (Cabinet Decision 41/2018): box 2 of its VAT return is filled.
ALTER TABLE companies ADD COLUMN tourist_refund_scheme BOOLEAN NOT NULL DEFAULT false;
