-- Date boundaries only, like ct_first_period_start/end. The day before a transition
-- gives the previous financial year end. No existing filing changes period.
ALTER TABLE companies ADD COLUMN ct_transitions jsonb NOT NULL DEFAULT '[]'::jsonb
    CHECK (jsonb_typeof(ct_transitions) = 'array');
