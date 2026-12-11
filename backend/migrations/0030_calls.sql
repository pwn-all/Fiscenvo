-- AI phone calls (docs/CALLS.md). Everything said or typed is sealed with the company key: the phone
-- number, goal and context (`data`), the transcript and the summary. Plain columns are for status,
-- limits and housekeeping only.
CREATE TABLE calls (
    id              UUID PRIMARY KEY,
    company_id      UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    customer_id     UUID,
    campaign_target UUID,
    created_by      UUID REFERENCES users(id) ON DELETE SET NULL,
    provider        TEXT NOT NULL,                   -- twilio | browser (a test call from the app)
    provider_ref    TEXT,                            -- the provider's call id
    status          TEXT NOT NULL DEFAULT 'queued',  -- queued, ringing, in_progress, completed, busy, no_answer, failed, canceled
    token_id        UUID,                            -- the call token; deleted when the call ends
    voicemail       BYTEA,                           -- sealed with a per-call key carried only by the provider's
                                                     -- AMD callback URL; set only when asked to leave one, cleared at the end
    answered_by     TEXT,                            -- the provider's answering-machine verdict (human, machine_…, fax, unknown)
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    started_at      TIMESTAMPTZ,
    ended_at        TIMESTAMPTZ,
    duration        INTEGER,
    outcome         TEXT,
    recording       BOOLEAN NOT NULL DEFAULT false,
    data            BYTEA NOT NULL,
    transcript_enc  BYTEA,
    summary_enc     BYTEA
);
CREATE INDEX calls_company_idx ON calls (company_id, created_at DESC);
CREATE INDEX calls_customer_idx ON calls (company_id, customer_id, created_at DESC);

-- Numbers that must not be called (the person said no, or an admin added them). Sealed like calls.
CREATE TABLE do_not_call (
    id          UUID PRIMARY KEY,
    company_id  UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    created_by  UUID REFERENCES users(id) ON DELETE SET NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    data        BYTEA NOT NULL
);
CREATE INDEX do_not_call_company_idx ON do_not_call (company_id);

-- A call token: its own key pair with the company key sealed to it, valid for one call only.
ALTER TABLE api_tokens DROP CONSTRAINT api_tokens_kind_check;
ALTER TABLE api_tokens ADD CONSTRAINT api_tokens_kind_check CHECK (kind IN ('api', 'messenger', 'agent', 'call'));
